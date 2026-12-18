//! The adapters that bring a history in (spec 031).
//!
//! Each module is a [`crate::SourceAdapter`] over a file the user uploaded
//! ([`crate::upload`]): parsing and extraction happen in this process and
//! nothing here reaches a host (B-8), so every adapter declares none.
//!
//! This module holds what they share: reading a staged upload, the cursor
//! over its items, and the time and identifier helpers the conversation
//! rules of B-9 need.

use std::sync::{Arc, Mutex};

use aicortex_types::Scope;
use rahi_types::UnixSeconds;
use ring::digest;
use serde_json::Value;

use crate::adapter::{AdapterContext, AdapterError, AdapterResult, Page, RawItem};
use crate::cursor::Cursor;
use crate::upload::{Staging, UploadId};

pub mod agent_session;
pub mod chat_export;
pub mod decision_feed;
pub mod extract;
pub mod readlater;
pub mod vault;

/// The option every upload backed adapter takes: the id of a staged file.
pub const UPLOAD_OPTION: &str = "upload";

/// The option that turns the extraction of B-3 off for a run.
pub const EXTRACT_OPTION: &str = "extract";

/// Parsed items, kept between the pages of one run so a large export is read
/// and parsed once rather than once per page.
#[derive(Debug, Default)]
pub(crate) struct Loaded(Mutex<Option<Held>>);

type Held = (Scope, UploadId, bool, Arc<Vec<RawItem>>);

impl Loaded {
    /// The items of the upload the run names, parsed with `parse` on first
    /// use.
    pub(crate) fn items(
        &self,
        staging: &Staging,
        ctx: &AdapterContext,
        extract: bool,
        parse: impl FnOnce(&[u8]) -> AdapterResult<Vec<RawItem>>,
    ) -> AdapterResult<Arc<Vec<RawItem>>> {
        let (scope, id) = upload_of(ctx)?;
        {
            let held = self.0.lock().map_err(|_| poisoned())?;
            if let Some((held_scope, held_id, held_extract, items)) = held.as_ref()
                && *held_scope == scope
                && *held_id == id
                && *held_extract == extract
            {
                return Ok(Arc::clone(items));
            }
        }
        // An export can be hundreds of MiB (D-5): reading and parsing it
        // blocks, so it runs off the async workers when it can, and without
        // the cache's lock held, so another run is never kept waiting on it.
        // Two runs that miss together each parse and keep what they parsed;
        // the cache holds whichever stored last, and a run whose upload it
        // no longer holds parses again on its next page.
        let load = || {
            let bytes = staging.read(&scope, &id).map_err(|_| {
                AdapterError::Fatal("the upload is not staged for this scope".to_owned())
            })?;
            parse(&bytes)
        };
        let items = Arc::new(blocking(load)?);
        *self.0.lock().map_err(|_| poisoned())? = Some((scope, id, extract, Arc::clone(&items)));
        Ok(items)
    }

    /// Forget what was parsed.
    pub(crate) fn clear(&self) {
        if let Ok(mut held) = self.0.lock() {
            *held = None;
        }
    }
}

/// Whether the lines of a note or a message are inside a fenced code block. A fence opens on
/// a line starting with three or more backticks or tildes and closes on a
/// line starting with at least as many of the same character, so a `~~~`
/// inside a backtick block (or the reverse) does not close it.
#[derive(Default)]
pub(crate) struct Fence(Option<(u8, usize)>);

impl Fence {
    /// Feed `line`; whether it was a fence line (opening or closing).
    pub(crate) fn at(&mut self, line: &str) -> bool {
        let line = line.trim_start();
        let Some(mark) = line.bytes().next().filter(|b| matches!(b, b'`' | b'~')) else {
            return false;
        };
        let run = line.bytes().take_while(|b| *b == mark).count();
        if run < 3 {
            return false;
        }
        match self.0 {
            None => {
                self.0 = Some((mark, run));
                true
            }
            Some((open, len)) if open == mark && run >= len => {
                self.0 = None;
                true
            }
            Some(_) => false,
        }
    }

    pub(crate) const fn open(&self) -> bool {
        self.0.is_some()
    }
}

/// A source-supplied id made safe to extend: `%` and `#` are percent
/// escaped, so the id never holds a `#`, and a suffix an adapter appends
/// after one (`#x<n>`, `#h<key>`, `#p<n>`) names a derivative or a child
/// that no item of the source can also name.
pub(crate) fn item_id(raw: &str) -> String {
    let mut id = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '%' => id.push_str("%25"),
            '#' => id.push_str("%23"),
            c => id.push(c),
        }
    }
    id
}

/// Run `work`, which blocks, without stalling the async worker that called
/// it: on a multi-threaded runtime the worker hands its other tasks off for
/// the duration. Elsewhere (no runtime, or a current-thread one, where that
/// hand-off is not available) it simply runs.
pub(crate) fn blocking<T>(work: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

fn poisoned() -> AdapterError {
    AdapterError::Fatal("an adapter's cache is unusable".to_owned())
}

/// The scope and the upload a run names (B-1).
pub(crate) fn upload_of(ctx: &AdapterContext) -> AdapterResult<(Scope, UploadId)> {
    let scope = ctx
        .scope()
        .cloned()
        .ok_or_else(|| AdapterError::Fatal("the run names no scope".to_owned()))?;
    let id = ctx
        .options()
        .get(UPLOAD_OPTION)
        .and_then(Value::as_str)
        .ok_or_else(|| AdapterError::Fatal("the run names no upload".to_owned()))
        .and_then(|text| {
            UploadId::parse(text)
                .map_err(|_| AdapterError::Fatal("the run names a malformed upload id".to_owned()))
        })?;
    Ok((scope, id))
}

/// Whether the run asks for the deterministic extraction of B-3: the option
/// `extract`, on unless it is `false`.
pub(crate) fn extracts(ctx: &AdapterContext) -> bool {
    ctx.options()
        .get(EXTRACT_OPTION)
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// The page of `items` that starts where `cursor` says (an item offset).
pub(crate) fn page_of(
    items: &[RawItem],
    ctx: &AdapterContext,
    cursor: Option<&Cursor>,
) -> AdapterResult<Page> {
    let start = match cursor {
        None => 0,
        Some(cursor) => cursor.as_str().parse::<usize>().map_err(|_| {
            AdapterError::Fatal("the cursor is not one this source wrote".to_owned())
        })?,
    };
    let end = start.saturating_add(ctx.page_limit()).min(items.len());
    let next = if end < items.len() {
        Some(Cursor::new(end.to_string()).map_err(|error| AdapterError::Fatal(error.to_string()))?)
    } else {
        None
    };
    Ok(Page {
        items: items.get(start..end).unwrap_or_default().to_vec(),
        next,
    })
}

/// A time an export states, as Unix seconds: a number (seconds, fractions
/// dropped) or an RFC 3339 string. `None` for anything else.
pub(crate) fn time_of(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64().filter(|at| *at <= MAX_SECONDS).or_else(|| {
            // Checked before the cast, so a huge or non-finite float is
            // refused rather than saturated to a time no export means.
            number
                .as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0 && *f <= MAX_SECONDS as f64)
                .map(|f| f as u64)
        }),
        Value::String(text) => parse_rfc3339(text),
        _ => None,
    }
}

/// The latest time a source may state: 9999-12-31T23:59:59Z, the last an
/// RFC 3339 date can write, so a number and a string share one range.
const MAX_SECONDS: u64 = 253_402_300_799;

/// `YYYY-MM-DDTHH:MM:SS[.f](Z|+hh:mm|-hh:mm)` as Unix seconds, or `None`.
pub(crate) fn parse_rfc3339(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = text.get(from..to)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    if bytes.len() < 20
        || !matches!(bytes.get(4), Some(b'-'))
        || !matches!(bytes.get(7), Some(b'-'))
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        || !matches!(bytes.get(13), Some(b':'))
        || !matches!(bytes.get(16), Some(b':'))
    {
        return None;
    }
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut at = 19;
    if matches!(bytes.get(at), Some(b'.')) {
        at += 1;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
    }
    let offset = match bytes.get(at)? {
        b'Z' | b'z' if at + 1 == bytes.len() => 0,
        sign @ (b'+' | b'-')
            if at + 6 == bytes.len() && matches!(bytes.get(at + 3), Some(b':')) =>
        {
            let (offset_hour, offset_minute) = (num(at + 1, at + 3)?, num(at + 4, at + 6)?);
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            let seconds = offset_hour * 3600 + offset_minute * 60;
            if *sign == b'+' { seconds } else { -seconds }
        }
        _ => return None,
    };
    let total =
        days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset;
    u64::try_from(total).ok()
}

/// The number of days in `month` of `year`, proleptic Gregorian.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn rfc3339_utc(at: u64) -> String {
    let secs = i64::try_from(at).unwrap_or(i64::MAX / 2);
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let doe = shifted.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The derived conversation id of B-9: `d:` and the lowercase hex SHA-256 of
/// the parser's identifier, the creation time in RFC 3339 UTC, and the first
/// text, joined by NUL.
#[must_use]
pub fn derived_conversation_id(parser: &str, created: UnixSeconds, first_text: &str) -> String {
    let mut material = Vec::new();
    material.extend_from_slice(parser.as_bytes());
    material.push(0);
    material.extend_from_slice(rfc3339_utc(created.get()).as_bytes());
    material.push(0);
    material.extend_from_slice(first_text.as_bytes());
    let hash = digest::digest(&digest::SHA256, &material);
    let mut id = String::from("d:");
    for byte in hash.as_ref() {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

#[cfg(test)]
mod tests {
    use super::{MAX_SECONDS, parse_rfc3339, time_of};
    use serde_json::json;

    #[test]
    fn a_numeric_time_outside_the_writable_range_is_refused() {
        assert_eq!(time_of(&json!(1_700_000_000)), Some(1_700_000_000));
        assert_eq!(time_of(&json!(1_700_000_000.5)), Some(1_700_000_000));
        assert_eq!(time_of(&json!(MAX_SECONDS)), Some(MAX_SECONDS));
        assert_eq!(time_of(&json!(MAX_SECONDS + 1)), None);
        assert_eq!(time_of(&json!(1e30)), None);
        assert_eq!(time_of(&json!(-1.0)), None);
        assert_eq!(parse_rfc3339("9999-12-31T23:59:59Z"), Some(MAX_SECONDS));
    }

    #[test]
    fn an_impossible_calendar_date_is_refused_rather_than_shifted() {
        assert_eq!(parse_rfc3339("2024-02-30T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2023-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2026-04-31T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        assert_eq!(parse_rfc3339("2000-02-29T00:00:00Z"), Some(951_782_400));
        assert_eq!(parse_rfc3339("1900-02-29T00:00:00Z"), None);
    }

    #[test]
    fn an_out_of_range_offset_is_refused() {
        assert_eq!(parse_rfc3339("2026-01-01T00:00:00+99:00"), None);
        assert_eq!(parse_rfc3339("2026-01-01T00:00:00+01:60"), None);
        assert_eq!(
            parse_rfc3339("2026-01-01T01:30:00+01:30"),
            parse_rfc3339("2026-01-01T00:00:00Z")
        );
    }
}

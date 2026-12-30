//! `/coordination/ingest`: what is reported from outside (spec 045 B-2, B-8, D-37).
//!
//! A report is kept as it was said and moves nothing, whatever its kind. So a report
//! that a request was resolved resolves none.

use aicortex_store::{CoordinationReports, Occurrence};
use aicortex_types::CoordinationEvent;
use aicortex_types::coordination_finding::Finding;
use aicortex_types::coordination_handback::Handback;
use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rahi_types::UnixSeconds;
use serde::{Deserialize, Serialize};

use crate::capture::now;
use crate::coordination::{Refused, body, comes_with, scope_of, sender, uuids};
use crate::coordination_read::found;
use crate::dto::ScopeRef;
use crate::router::{Api, Caller};

/// `POST /coordination/ingest`: an occurrence, of any kind but `content-erased`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestRequest {
    /// The project scope it is reported to. Its owner may be somebody else.
    pub scope: ScopeRef,
    /// What happened, as its sender says.
    pub event: CoordinationEvent,
    /// What was found by it, at most 64. Each points at evidence of the event.
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// What comes back for the packet of the revision that the event names, when it reports
    /// work.
    #[serde(default)]
    pub handback: Option<Handback>,
}

/// That a report is kept. It says nothing of work, here or elsewhere.
#[derive(Debug, Serialize)]
pub struct IngestOut {
    /// The place in the scope's order.
    pub seq: u64,
    /// When it was recorded.
    pub recorded: UnixSeconds,
    /// Whether this very body was recorded before.
    pub repeated: bool,
    /// How what it is about stands now: `current`, `earlier_revision`, `closed`,
    /// `unknown_request` or `no_request`.
    pub relation: &'static str,
}

/// `POST /coordination/ingest`: 201 with the receipt, or 200 for a repeat.
///
/// # Errors
///
/// 400 for a malformed body, 404 without a grant in the scope, 410 when what the
/// request says was erased, and 422 when the scope keeps as many reports as it can.
pub async fn ingest(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> Result<Response, Refused> {
    let sent: IngestRequest = body(&bytes)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    uuids(&sent.event, None)?;
    comes_with(&sent.event, sent.handback.as_ref())?;
    let occurrence = Occurrence {
        event: &sent.event,
        findings: &sent.findings,
        original: &bytes,
    };
    let by = sender(&caller);
    let store = api.app.store();
    let done = found(CoordinationReports::record(store, &scope, &by, occurrence, now()).await?)?;
    let status = if done.repeated {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    let told = IngestOut {
        seq: done.seq,
        recorded: done.recorded,
        repeated: done.repeated,
        relation: done.relation.label(),
    };
    Ok((status, Json(told)).into_response())
}

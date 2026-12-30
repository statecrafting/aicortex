//! `/coordination/findings/settle`: a resolver decides which of several findings is
//! kept (spec 045 B-7, D-42).
//!
//! It is a route of its own because nothing that is reported from outside settles
//! anything (B-8).

use std::collections::BTreeSet;

use aicortex_store::{CoordinationReports, Settling};
use aicortex_types::CoordinationEvent;
use aicortex_types::coordination_finding::{Aspect, FindingSubject};
use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rahi_types::UnixSeconds;
use serde::{Deserialize, Serialize};

use crate::capture::now;
use crate::coordination::{Refused, body, scope_of, sender};
use crate::coordination_findings::like;
use crate::coordination_read::found;
use crate::dto::ScopeRef;
use crate::router::{Api, Caller};

/// `POST /coordination/findings/settle`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleRequest {
    /// The project scope.
    pub scope: ScopeRef,
    /// The occurrence, of the kind `observation-corrected`, about no request. It
    /// supersedes reports of findings that are not kept.
    pub event: CoordinationEvent,
    /// What the findings are about.
    pub subject: FindingSubject,
    /// Which of its properties.
    pub aspect: Aspect,
    /// The commit, for a property of one.
    #[serde(default)]
    pub commit: Option<String>,
    /// The number of the report whose finding is kept, or `null` for none. It has to be
    /// said.
    #[serde(deserialize_with = "Option::deserialize")]
    pub keep: Option<u64>,
    /// The numbers of the reports of all the findings that stand.
    pub saw: BTreeSet<u64>,
    /// Why.
    pub reason: String,
}

/// That it is recorded.
#[derive(Debug, Serialize)]
pub struct SettleOut {
    /// The place in the scope's order.
    pub seq: u64,
    /// When it was recorded.
    pub recorded: UnixSeconds,
    /// Whether this very body was recorded before.
    pub repeated: bool,
}

/// `POST /coordination/findings/settle`: 201 with the receipt, or 200 for a repeat.
///
/// # Errors
///
/// 400 for a malformed body, 403 without a resolver's grant or where a person has to
/// decide, 404 without any grant, 409 when other findings stand by now, and what the
/// store refuses, each with a code of its own.
pub async fn settle(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> Result<Response, Refused> {
    let sent: SettleRequest = body(&bytes)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    let like = like(sent.subject, sent.aspect, sent.commit)?;
    let settling = Settling {
        event: &sent.event,
        like: &like,
        keep: sent.keep,
        saw: &sent.saw,
        reason: &sent.reason,
        original: &bytes,
    };
    let (store, by) = (api.app.store(), sender(&caller));
    let done = CoordinationReports::settle(store, &scope, &by, settling, now()).await?;
    let done = found(done)?;
    let status = if done.repeated {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    let told = SettleOut {
        seq: done.seq,
        recorded: done.recorded,
        repeated: done.repeated,
    };
    Ok((status, Json(told)).into_response())
}

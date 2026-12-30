//! `/coordination/changes` and `/coordination/cursor`: catching up (spec 045 B-4,
//! D-33).
//!
//! A consumer reads the changes after its position, applies them, and confirms the
//! position it reached. A wakeup only says that there may be something to read.

use aicortex_recall::{
    CoordinationEnvelope, FRAMING_STATEMENT, FRAMING_VERSION, frame_coordination,
};
use aicortex_store::{Change, CoordinationReader, Position};
use aicortex_types::RequestRef;
use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use rahi_types::{Error, Sub, UnixSeconds};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::coordination::{Refused, body, scope_of, sender};
use crate::coordination_read::{found, named, normalized, query, unstored};
use crate::dto::ScopeRef;
use crate::error::{ApiError, ApiResult};
use crate::router::{Api, Caller};

/// How many changes a page has when the caller names no number.
const PAGE: u32 = 50;

/// `GET /coordination/changes`: whose, and from where.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangesQuery {
    /// The project of the scope.
    pub project: String,
    /// Its owner; the caller when absent.
    #[serde(default)]
    pub owner: Option<String>,
    /// The name by which this reader confirms what it applied.
    pub consumer: String,
    /// The position to read on from; what the consumer confirmed last when absent.
    #[serde(default)]
    pub after: Option<String>,
    /// How many at the most.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// `POST /coordination/cursor`: everything up to a position is applied.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmRequest {
    /// The project scope.
    pub scope: ScopeRef,
    /// The reader.
    pub consumer: String,
    /// The position that it reached.
    pub position: String,
}

/// `DELETE /coordination/cursor`: a reader that will not come back.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgetRequest {
    /// The project scope.
    pub scope: ScopeRef,
    /// The reader.
    pub consumer: String,
}

/// One event, without the text of anything.
#[derive(Serialize)]
pub struct ChangeOut {
    /// The place in the scope's order.
    pub seq: u64,
    /// The subject that sent it.
    pub by: Sub,
    /// What happened.
    pub kind: &'static str,
    /// The revision it is about.
    pub request: Option<RequestRef>,
    /// The version it led to.
    pub version: Option<u64>,
    /// Where the work stood then.
    pub work: Option<&'static str>,
    /// When it was recorded.
    pub recorded: UnixSeconds,
    /// Whether it is history from an archive, which `by` imported. Then it says nothing
    /// of how anything stands (D-45).
    pub archived: bool,
    /// The event's own source and id, its conversation and its run; of history also
    /// what the archive claims of it.
    pub said: CoordinationEnvelope,
}

/// A page of changes.
#[derive(Serialize)]
pub struct ChangesResponse {
    /// The version of the framing sentence.
    pub framing_version: u32,
    /// The framing sentence, ahead of every envelope.
    pub framing: &'static str,
    /// In their order. None means that there is nothing new.
    pub changes: Vec<ChangeOut>,
    /// Where to read on, and what to confirm once these are applied.
    pub next: String,
    /// Whether there are more now.
    pub more: bool,
}

/// What a consumer confirmed.
#[derive(Debug, Serialize)]
pub struct Confirmed {
    /// The last position it confirmed.
    pub position: String,
}

fn position(text: &str) -> ApiResult<Position> {
    text.parse()
        .map_err(|_| ApiError::invalid("this is no position"))
}

fn shown(change: Change) -> Result<ChangeOut, Error> {
    let mut said = json!({
        "source": change.event.source.as_str(),
        "id": change.event.id.as_str(),
        "conversation": change.conversation.as_str(),
        "run": change.run.as_ref().map(|run| run.as_str()),
    });
    if let (Some(claim), Some(said)) = (&change.claim, said.as_object_mut()) {
        let claimed = json!({
            "by": claim.by, "client": claim.client, "seq": claim.seq,
            "recorded": claim.recorded, "revision": claim.revision,
            "version": claim.version, "work": claim.work.map(|work| work.label()),
        });
        said.insert("claimed".to_owned(), claimed);
    }
    let said = frame_coordination(&change.seq.to_string(), &normalized(said))
        .map_err(|error| Error::Integrity(format!("a change does not frame: {error}")))?;
    Ok(ChangeOut {
        seq: change.seq,
        by: change.by,
        kind: change.kind.label(),
        request: change.request,
        version: change.version,
        work: change.work.map(|work| work.label()),
        recorded: change.recorded,
        archived: change.archived,
        said,
    })
}

/// `GET /coordination/changes`: what happened after a position. The same position
/// gives the same changes again.
///
/// # Errors
///
/// 400 for a malformed query, 404 without a grant in the scope, 409 with the
/// watermark when the position cannot be read on from.
pub async fn changes(
    State(api): State<Api>,
    caller: Caller,
    asked: Result<Query<ChangesQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let asked = query(asked)?;
    let after = asked.after.as_deref().map(position).transpose()?;
    let scope = named(&caller, asked.project, asked.owner)?;
    let page = found(
        CoordinationReader::changes(
            api.app.store(),
            &scope,
            &sender(&caller),
            &asked.consumer,
            after.as_ref(),
            asked.limit.unwrap_or(PAGE),
        )
        .await?,
    )?;
    Ok(unstored(Json(ChangesResponse {
        framing_version: FRAMING_VERSION,
        framing: FRAMING_STATEMENT,
        changes: page
            .changes
            .into_iter()
            .map(shown)
            .collect::<Result<_, _>>()?,
        next: page.next.to_string(),
        more: page.more,
    })))
}

/// `POST /coordination/cursor`: 200 with what is confirmed now. An earlier position
/// than that changes nothing.
///
/// # Errors
///
/// As [`changes`]; 409 beyond what the consumer was served, and past a request that
/// is for the caller and that nobody fetched.
pub async fn confirm(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> Result<Json<Confirmed>, Refused> {
    let sent: ConfirmRequest = body(&bytes)?;
    let to = position(&sent.position)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    let by = sender(&caller);
    let store = api.app.store();
    let read = CoordinationReader::confirm(store, &scope, &by, &sent.consumer, &to).await?;
    Ok(Json(Confirmed {
        position: found(read)?.to_string(),
    }))
}

/// `DELETE /coordination/cursor`: 204 when the caller had such a consumer.
///
/// # Errors
///
/// 400 for a malformed body, 404 when there was none.
pub async fn forget(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> Result<StatusCode, Refused> {
    let sent: ForgetRequest = body(&bytes)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    let by = sender(&caller);
    let read = CoordinationReader::forget(api.app.store(), &scope, &by, &sent.consumer).await?;
    if found(read)? {
        return Ok(StatusCode::NO_CONTENT);
    }
    Err(ApiError::not_found().into())
}

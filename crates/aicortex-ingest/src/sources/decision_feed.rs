//! Authenticated session capture, with transactional replay protection (033 B-2 to B-7).

use aicortex_api::{Api, ApiError, ApiResult, ApiRoute, ApiScope, Caller, verdicts};
use aicortex_gate::{
    Candidate, DigestRef, KIND_QUARANTINE, KIND_REFUSE, Origin, Reason, Verdict, ledger_entry,
};
use aicortex_store::{
    Captured, DIGEST_ALGORITHM, DecisionKey, DecisionKeyRepo, DecisionOutbox, DecisionRefRepo,
    Lifecycle, MemoryRepo, RefKind, ScopeId,
};
use aicortex_types::{MemoryId, Scope, Status};
use axum::{
    Json,
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
    routing::post,
};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Envelope, Statement, TxnBuilder, Value};
use rahi_types::{Error, Revision, UnixSeconds};
use serde::Serialize;

use super::agent_session::{self, MAX_REQUEST_BYTES, SessionEvent};
use crate::{ItemRepo, SourceId};

/// The mapping source of refused events. It is apart from the admitted ones, so
/// a refusal never answers for an event as a stored memory does (033 B-6).
const REFUSED_SOURCE: &str = "session-refusals";

/// Content-free per-event receipt (033 B-2, B-7).
#[derive(Debug, Serialize)]
pub struct Ack {
    /// The stored memory, absent for a gate refusal (033 B-7).
    pub id: Option<MemoryId>,
    /// admitted, merged, quarantined, refused, or duplicate (033 B-6, B-7).
    pub state: &'static str,
}

/// Routes for the API extension seam; no egress or registry entry (033 B-2).
#[must_use]
pub fn routes() -> Vec<ApiRoute> {
    vec![ApiRoute::new(
        "/ingest/sessions",
        ApiScope::MemoryWrite,
        post(receive),
    )]
}

async fn receive(
    State(api): State<Api>,
    caller: Caller,
    request: Request,
) -> ApiResult<Json<Vec<Ack>>> {
    // Bound the stream itself, including requests without Content-Length, before parsing.
    let bytes = to_bytes(request.into_body(), MAX_REQUEST_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "session requests are at most 256 KiB",
            )
        })?;
    let events = agent_session::parse(&bytes)?;
    // No event commits if another event is malformed or names an unreachable scope.
    let scoped = events
        .into_iter()
        .map(|event| {
            let scope = event.destination(caller.sub())?;
            Ok((event, scope))
        })
        .collect::<ApiResult<Vec<_>>>()?;
    let mut receipts = Vec::with_capacity(scoped.len());
    for (event, scope) in scoped {
        receipts.push(capture(&api, &event, &scope).await?);
    }
    Ok(Json(receipts))
}

fn internal(_: impl core::fmt::Display) -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "session_capture_failed",
        "the session event could not be stored; retry later",
    )
}

async fn capture(api: &Api, event: &SessionEvent, scope: &Scope) -> ApiResult<Ack> {
    // A reserved intake namespace keeps arbitrary producer names from colliding
    // with pull-adapter mappings. Tuple encoding avoids concatenation collisions.
    let source = SourceId::new("session-events").map_err(internal)?;
    let key =
        serde_json::to_string(&(event.producer.id.as_str(), &event.event_id)).map_err(internal)?;
    // The unique mapping insert rolls back the entire losing transaction.
    // Re-read after a concurrent capture, merge, supersession, or response loss.
    for _ in 0..3 {
        if let Some(previous) = ItemRepo::lookup(api.app.store(), scope, &source, &key)
            .await
            .map_err(internal)?
        {
            return Ok(Ack {
                id: Some(previous.memory),
                state: "duplicate",
            });
        }
        let at = aicortex_api::capture::now();
        let mut parts = event.memory_parts(scope.clone(), at)?;
        let old = if let Some(id) = event.corrects {
            MemoryRepo::new()
                .get(api.app.store(), scope, id)
                .await
                .map_err(internal)?
                .filter(|memory| memory.status != Status::Erased)
                .map(|memory| memory.id)
        } else {
            None
        };
        if let Some(old) = old {
            parts.provenance.derived_from.push(old);
        }
        // The bearer establishes the submitting channel, not the truth of the
        // producer's actor claim. All mapped trust remains Assertion (033 B-3).
        let candidate = Candidate::new(parts, Origin::Authenticated);
        let verdict = api.gate.evaluate(&candidate);
        verdicts::count(&verdict);
        // Judged each time, so an event that passes now is admitted; a refusal
        // already on record for this reason stages nothing more (033 B-6).
        let refusal = match &verdict {
            Verdict::Refuse(reason) => Some((
                SourceId::new(REFUSED_SOURCE).map_err(internal)?,
                refusal_key(&key, reason),
            )),
            Verdict::Admit(_) | Verdict::Quarantine(..) => None,
        };
        if let Some((refused, refused_key)) = &refusal
            && ItemRepo::lookup(api.app.store(), scope, refused, refused_key)
                .await
                .map_err(internal)?
                .is_some()
        {
            return Ok(Ack {
                id: None,
                state: "refused",
            });
        }
        let mut txn = TxnBuilder::new();
        let captured = if let Some(admitted) = verdict.admitted() {
            let work = Envelope::new(
                "memory",
                Some(scope.owner.as_str().to_owned()),
                admitted.memory().id.to_string(),
                Revision::new(1),
            );
            let lifecycle = Lifecycle::new();
            // A quarantined assertion must not remove an active claim from recall.
            let captured = match old.filter(|_| matches!(verdict, Verdict::Admit(_))) {
                Some(old) => {
                    lifecycle
                        .correct(api.app.store(), &mut txn, admitted, old, &work)
                        .await
                }
                None => {
                    lifecycle
                        .capture(api.app.store(), &mut txn, admitted, &work)
                        .await
                }
            }
            .map_err(internal)?;
            Some(captured)
        } else {
            None
        };
        let id = captured.map(Captured::id);
        let merged = captured.is_some_and(Captured::is_merge);
        stage_decision(api, &mut txn, &candidate, &verdict, id, merged, at).map_err(internal)?;
        if let Some(id) = id {
            txn.push(claim_key(scope, &source, &key, id, "session-event-v1", at));
        } else if let Some((refused, refused_key)) = &refusal {
            // No memory has this id: it is the one the Decision's id carries.
            let id = candidate.parts.id;
            txn.push(claim_key(
                scope,
                refused,
                refused_key,
                id,
                "session-refusal-v1",
                at,
            ));
        }
        if api.app.store().txn(txn.into_statements()).await.is_ok() {
            return Ok(Ack {
                id,
                state: match verdict {
                    _ if merged => "merged",
                    Verdict::Admit(_) => "admitted",
                    Verdict::Quarantine(..) => "quarantined",
                    Verdict::Refuse(_) => "refused",
                },
            });
        }
    }
    // One last read also acknowledges a winner of the final attempt.
    if let Some(previous) = ItemRepo::lookup(api.app.store(), scope, &source, &key)
        .await
        .map_err(internal)?
    {
        return Ok(Ack {
            id: Some(previous.memory),
            state: "duplicate",
        });
    }
    Err(internal("transaction did not commit"))
}

/// Unlike `ItemRepo`'s upsert, this plain insert cannot repoint a key: only one
/// concurrent request can commit its memory, its Decision and its outbox work.
fn claim_key(
    scope: &Scope,
    source: &SourceId,
    key: &str,
    id: MemoryId,
    digest: &'static str,
    at: UnixSeconds,
) -> Statement {
    Statement::with_params(
        "INSERT INTO ingest_item (scope_id, source_id, external_id, memory_id, digest, touched) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(source.as_str()),
            Value::from(key),
            Value::from(id.to_string()),
            Value::from(digest),
            Value::Integer(crate::cursor::seconds(at)),
        ],
    )
}

/// The event's identity as a digest, with the reason it was refused for. An
/// event id is the producer's own text, so a refused one is not kept.
fn refusal_key(event: &str, reason: &Reason) -> String {
    let event = blake3::hash(event.as_bytes()).to_hex();
    format!("{event}:{}", reason.code())
}

fn stage_decision(
    api: &Api,
    txn: &mut TxnBuilder,
    candidate: &Candidate,
    verdict: &Verdict,
    stored: Option<MemoryId>,
    merged: bool,
    at: UnixSeconds,
) -> Result<(), Error> {
    let Some(reason) = verdict.reason().filter(|_| !merged) else {
        return Ok(());
    };
    let scope = &candidate.parts.scope;
    let key = DecisionKey::mint()?;
    let digest = DigestRef {
        digest: key.digest(&api.gate.digest_material(candidate)),
        algorithm: DIGEST_ALGORITHM.into(),
        key_id: key.id().to_string(),
    };
    DecisionKeyRepo::stage(txn, scope, &key, stored, at);
    let kind = if matches!(verdict, Verdict::Refuse(_)) {
        KIND_REFUSE
    } else {
        KIND_QUARANTINE
    };
    let entry = ledger_entry(kind, reason, scope, &scope.owner, &digest, stored);
    let id = format!("{kind}-{}", candidate.parts.id);
    if let Some(memory) = stored {
        DecisionRefRepo::stage(txn, scope, memory, &id, RefKind::Quarantine, at);
    }
    let decision = Decision::new(
        DecisionId::new(&id),
        DecisionKind::new(kind),
        entry.actor,
        if entry.denied {
            Outcome::Deny
        } else {
            Outcome::Allow
        },
        entry.reason,
    )
    .with_payload(entry.payload);
    txn.push(DecisionOutbox::stage(scope, &decision, at)?);
    Ok(())
}

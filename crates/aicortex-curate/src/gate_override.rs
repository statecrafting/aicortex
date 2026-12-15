//! Interactive, digest-bound gate overrides (spec 068 B-1 to B-9).

use aicortex_api::capture::now;
use aicortex_api::dto::{CandidateIn, ScopeRef};
use aicortex_api::{Api, ApiError, ApiResult, Caller};
use aicortex_gate::{Candidate, KIND_REFUSE, Origin, Override};
use aicortex_store::gate_override_table::OverrideAdmission;
use aicortex_store::{DecisionKeyId, DecisionKeyRepo, DecisionOutbox, GateOverrideRepo, Lifecycle};
use aicortex_types::{
    Actor, ActorId, DecisionRef, Importance, MemoryBody, MemoryId, MemoryParts, Provenance, Scope,
    SourceRef, SourceSystem, TrustClass,
};
use axum::{Json, body::Bytes, extract::State, http::StatusCode};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Envelope, TxnBuilder};
use rahi_types::{Revision, UnixSeconds};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ReviewQueue;

/// The single refused candidate resubmitted by an operator (068 B-1).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverrideRequest {
    /// Defaults to the caller's personal scope.
    pub scope: Option<ScopeRef>,
    /// The original gate refusal Decision.
    pub refusal_decision: String,
    /// The gate reason being overridden.
    pub reason_code: String,
    /// Operator prose kept only in erasable storage.
    pub justification: String,
    /// Capture's candidate shape.
    pub candidate: CandidateIn,
}

/// Bare identifiers only, never the refused content (068 B-1).
#[derive(Serialize)]
pub struct OverrideResponse {
    /// The new admitted memory.
    pub memory: MemoryId,
    /// The successful override Decision.
    pub decision: String,
    /// Its acknowledgement item.
    pub review_item: String,
}

/// HTTP-only entry point, behind `memory.admin` (068 B-1, B-2).
///
/// # Errors
/// Authorization, binding, admission or store failure, as sanitized Problems.
pub async fn override_gate(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> ApiResult<Json<OverrideResponse>> {
    if caller.is_service() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "interactive_principal_required",
            "gate overrides require a person's token",
        ));
    }
    let request: OverrideRequest = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::invalid("malformed override request"))?;
    let scope = request
        .scope
        .as_ref()
        .unwrap_or(&ScopeRef::personal())
        .resolve(caller.sub())
        .map_err(|error| ApiError::new(error.status(), "invalid_scope", "scope is unavailable"))?;
    if request.justification.trim().is_empty() {
        return Err(ApiError::invalid("an override requires a justification"));
    }
    apply(&api, &caller, &scope, &request)
        .await
        .map(Json)
        .map_err(|error| {
            ApiError::new(
                error.status(),
                error.code(),
                "the override could not be completed",
            )
        })
}

fn mismatch_problem() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "gate_override_refused",
        "the refusal cannot be overridden",
    )
}

fn invalid_candidate() -> ApiError {
    ApiError::invalid("invalid override candidate")
}

// Validate before echoing an identifier into the permanent chain. Arbitrary
// request prose must never masquerade as a refusal identifier (068 B-6, B-9).
fn refusal_id(value: &str) -> Option<&str> {
    let suffix = value.strip_prefix(KIND_REFUSE)?.strip_prefix('-')?;
    let id = Uuid::parse_str(suffix).ok()?;
    (id.to_string() == suffix).then_some(value)
}

async fn refused(
    api: &Api,
    caller: &Caller,
    scope: &Scope,
    request: &OverrideRequest,
    binding: Option<(&Scope, &str)>,
    count: bool,
) -> ApiResult<OverrideResponse> {
    let at = now();
    let decision = Decision::new(
        DecisionId::new(format!("gate.override_refused-{}", Uuid::now_v7())),
        DecisionKind::new("gate.override_refused"),
        caller.sub().clone(),
        Outcome::Deny,
        "an operator gate override was refused",
    )
    .with_payload(serde_json::json!({
        "operator_sub": caller.sub().as_str(), "scope": scope.to_string(),
        "refusal_decision": refusal_id(&request.refusal_decision), "reason_code": "policy_denied",
    }));
    let mut txn = TxnBuilder::new();
    if count && let Some((original_scope, key)) = binding {
        GateOverrideRepo::mismatch(
            &mut txn,
            original_scope,
            &request.refusal_decision,
            key,
            caller.sub(),
            at,
        );
    }
    txn.push(DecisionOutbox::stage(scope, &decision, at)?);
    api.app
        .store()
        .txn(txn.into_statements())
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "override_audit_unavailable",
                "override audit is unavailable",
            )
        })?;
    Err(mismatch_problem())
}

async fn apply(
    api: &Api,
    caller: &Caller,
    scope: &Scope,
    request: &OverrideRequest,
) -> ApiResult<OverrideResponse> {
    let store = api.app.store();
    let Some(id) = refusal_id(&request.refusal_decision) else {
        return refused(api, caller, scope, request, None, false).await;
    };
    let Some(original) =
        GateOverrideRepo::refusal(store, api.app.ledger(), caller.sub(), id).await?
    else {
        return refused(api, caller, scope, request, None, false).await;
    };
    let payload = original.payload.as_value();
    let key = payload
        .pointer("/digest/key_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let original_scope = refusal_scope(caller, payload);
    let Some(original_scope) = original_scope else {
        return refused(api, caller, scope, request, None, false).await;
    };
    let binding = Some((&original_scope, key));
    if let Some(state) = GateOverrideRepo::state(store, &original_scope, id).await?
        && (state.locked != 0 || state.memory_id.is_some())
    {
        return refused(api, caller, scope, request, binding, false).await;
    }
    if original.kind.as_str() != KIND_REFUSE
        || payload.get("scope").and_then(serde_json::Value::as_str)
            != Some(scope.to_string().as_str())
        || original_scope != *scope
        || payload
            .get("reason_code")
            .and_then(serde_json::Value::as_str)
            != Some(request.reason_code.as_str())
        || payload
            .pointer("/digest/algorithm")
            .and_then(serde_json::Value::as_str)
            != Some(aicortex_store::DIGEST_ALGORITHM)
    {
        return refused(api, caller, scope, request, binding, true).await;
    }
    let at = now();
    let mut candidate = candidate(caller, scope, &request.candidate, at)?;
    let expected = payload
        .pointer("/digest/digest")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if !DecisionKeyRepo::verify(
        store,
        scope,
        &DecisionKeyId::parse(key),
        &api.gate.digest_material(&candidate),
        expected,
    )
    .await?
    {
        return refused(api, caller, scope, request, binding, true).await;
    }
    // The binding material excludes ids. Mint the admitted identity only
    // after verification, as required by 068 B-3.
    let memory = MemoryId::now_v7();
    candidate.parts.id = memory;
    let decision_id = format!("gate.override-{}", Uuid::now_v7());
    let reference = DecisionRef::new(decision_id.clone()).map_err(|_| invalid_candidate())?;
    let over = Override::new(
        memory,
        &request.reason_code,
        &request.justification,
        caller.sub().clone(),
        reference,
    )
    .map_err(|_| invalid_candidate())?;
    let Ok(verdict) = api.gate.evaluate_overridden(&candidate, &over) else {
        return refused(api, caller, scope, request, binding, true).await;
    };
    let Some(admitted) = verdict.admitted() else {
        return refused(api, caller, scope, request, binding, true).await;
    };
    let decision = Decision::new(DecisionId::new(&decision_id), DecisionKind::new("gate.override"),
        caller.sub().clone(), Outcome::Allow, "an operator admitted one refused candidate")
        .with_payload(serde_json::json!({"operator_sub": caller.sub().as_str(), "scope": scope.to_string(),
            "refusal_decision": id, "reason_code": request.reason_code, "memory_id": memory.to_string()}));
    let mut txn = TxnBuilder::new();
    GateOverrideRepo::admit(
        &mut txn,
        &OverrideAdmission {
            refusal: id,
            scope,
            key,
            memory,
            by: caller.sub(),
            reason: &request.reason_code,
            justification: &request.justification,
            now: at,
        },
    );
    let work = Envelope::new(
        "memory",
        Some(scope.owner.as_str().to_owned()),
        memory.to_string(),
        Revision::new(1),
    );
    let captured = Lifecycle::new()
        .capture(store, &mut txn, admitted, &work)
        .await?;
    // A merge would keep the prior actor and provenance. Refuse rather than
    // misreport that existing record as this operator's new admission (068 B-5).
    if captured.is_merge() {
        return refused(api, caller, scope, request, binding, false).await;
    }
    let review_item = ReviewQueue::stage_gate_override(&mut txn, scope, memory, caller.sub(), at)?;
    txn.push(DecisionOutbox::stage(scope, &decision, at)?);
    if store.txn(txn.into_statements()).await.is_err() {
        return refused(api, caller, scope, request, binding, false).await;
    }
    Ok(OverrideResponse {
        memory,
        decision: decision_id,
        review_item,
    })
}

// Capture refusals need not create a scope row. Reconstruct only scopes owned
// by this operator, then verify the binding against their derived id (068 B-3).
fn refusal_scope(caller: &Caller, payload: &serde_json::Value) -> Option<Scope> {
    let display = payload.get("scope")?.as_str()?;
    let suffix = display
        .strip_prefix(caller.sub().as_str())?
        .strip_prefix('/')?;
    let owner = caller.sub().clone();
    if suffix == "personal" {
        Some(Scope::personal(owner))
    } else if let Some(key) = suffix.strip_prefix("project/") {
        Some(Scope::project(
            owner,
            aicortex_types::ProjectKey::new(key).ok()?,
        ))
    } else {
        let key = suffix.strip_prefix("shared/")?;
        Some(Scope::shared(
            owner,
            aicortex_types::ShareKey::new(key).ok()?,
        ))
    }
}

fn candidate(
    caller: &Caller,
    scope: &Scope,
    input: &CandidateIn,
    at: UnixSeconds,
) -> ApiResult<Candidate> {
    let mut body = MemoryBody::text(input.text.clone());
    if let Some(title) = &input.title {
        body = body.with_title(title.clone());
    }
    let named = input.source.as_ref();
    let system = match named.and_then(|source| source.system.clone()) {
        Some(system) => SourceSystem::new(system).map_err(|_| invalid_candidate())?,
        None => caller
            .client_id()
            .and_then(|id| SourceSystem::new(id.to_ascii_lowercase()).ok())
            .map_or_else(|| SourceSystem::new("aicortex-api"), Ok)
            .map_err(|_| invalid_candidate())?,
    };
    let mut source = SourceRef::new(system);
    if let Some(value) = named.and_then(|source| source.external_id.clone()) {
        source = source.with_external_id(value);
    }
    if let Some(value) = named.and_then(|source| source.locator.clone()) {
        source = source.with_locator(value);
    }
    let mut actor =
        Actor::human(ActorId::new(caller.sub().as_str()).map_err(|_| invalid_candidate())?);
    if let Some(client) = caller.client_id() {
        actor = actor.labelled(client);
    }
    Ok(Candidate::new(
        MemoryParts {
            id: MemoryId::from_uuid(Uuid::nil()),
            scope: scope.clone(),
            kind: input.kind,
            body,
            actor,
            provenance: Provenance::captured(
                source,
                input.captured_at.map_or(at, UnixSeconds::new),
                at,
            ),
            trust: TrustClass::Assertion,
            importance: Importance::at(at).map_err(|_| invalid_candidate())?,
            created: at,
        },
        Origin::Authenticated,
    ))
}

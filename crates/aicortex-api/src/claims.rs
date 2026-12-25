//! `/claims`: take, renew, release and list work claims (spec 035 B-2, B-4,
//! B-8, B-9, D-8).
//!
//! The holder is the client that presented the token, never a name in the
//! request. A claim key is free text and may hold content, so it travels in the
//! body and appears in no path, no query and no refusal.

use aicortex_store::claims_repo::{Renewal, Take, WorkClaim, WorkClaimRepo};
use aicortex_types::{ActorId, Scope};
use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rahi_store::TxnBuilder;
use rahi_types::{Error, UnixSeconds};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::agents::{AgentsQuery, scope_of};
use crate::capture::now;
use crate::dto::{ClaimRef, ScopeRef};
use crate::error::{ApiError, ApiResult, PROBLEM_JSON, Problem};
use crate::router::{Api, Caller};

/// `POST /claims`: the work, and for how long.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakeRequest {
    /// The scope the claim is in; the caller's personal scope when absent.
    #[serde(default)]
    pub scope: Option<ScopeRef>,
    /// The piece of work the claim is in, instead of a scope (B-5).
    #[serde(default)]
    pub work: Option<String>,
    /// The name of the work, which the agents agree on.
    pub key: String,
    /// How long the claim runs, in seconds.
    pub seconds: u32,
}

/// `PATCH /claims`: which claim, and for how long from now.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewRequest {
    /// The scope the claim is in; the caller's personal scope when absent.
    #[serde(default)]
    pub scope: Option<ScopeRef>,
    /// The piece of work the claim is in, instead of a scope (B-5).
    #[serde(default)]
    pub work: Option<String>,
    /// The name of the work.
    pub key: String,
    /// The claim token the claim was taken with.
    pub token: i64,
    /// How long the claim runs from now, in seconds.
    pub seconds: u32,
}

/// `DELETE /claims`: which claim.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseRequest {
    /// The scope the claim is in; the caller's personal scope when absent.
    #[serde(default)]
    pub scope: Option<ScopeRef>,
    /// The piece of work the claim is in, instead of a scope (B-5).
    #[serde(default)]
    pub work: Option<String>,
    /// The name of the work.
    pub key: String,
    /// The claim token the claim was taken with.
    pub token: i64,
}

/// One claim, as this surface shows it (B-4).
#[derive(Debug, Serialize)]
pub struct ClaimOut {
    /// The name of the work.
    pub key: String,
    /// The client that holds it.
    pub holder: String,
    /// The claim token a guarded write carries.
    pub token: i64,
    /// The first second it no longer holds.
    pub expires: UnixSeconds,
    /// When it was taken or last renewed.
    pub renewed: UnixSeconds,
}

impl From<WorkClaim> for ClaimOut {
    fn from(claim: WorkClaim) -> Self {
        Self {
            key: claim.key,
            holder: claim.holder.as_str().to_owned(),
            token: claim.token,
            expires: claim.expires,
            renewed: claim.renewed,
        }
    }
}

/// `GET /claims`: every claim running in the scope, by key.
#[derive(Debug, Serialize)]
pub struct ClaimsResponse {
    /// The claims.
    pub claims: Vec<ClaimOut>,
}

/// The 409 of a held key: a problem document that also names the holder and the
/// end (FR-001), as members a client reads without parsing prose.
#[derive(Debug, Serialize)]
struct HeldProblem {
    #[serde(flatten)]
    problem: Problem,
    holder: String,
    expires: UnixSeconds,
}

fn held(claim: &WorkClaim) -> Result<Response, ApiError> {
    let error = ApiError::new(
        StatusCode::CONFLICT,
        "claim_held",
        "another holder has this claim until it expires or is released",
    );
    let body = serde_json::to_vec(&HeldProblem {
        problem: error.problem(),
        holder: claim.holder.as_str().to_owned(),
        expires: claim.expires,
    })
    .map_err(|error| Error::Integrity(format!("a refusal does not serialize: {error}")))?;
    let kind = HeaderValue::from_static(PROBLEM_JSON);
    Ok((error.status(), [(header::CONTENT_TYPE, kind)], body).into_response())
}

fn lost() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "claim_lost",
        "this client does not hold that claim under that token",
    )
}

/// The client that asks (B-1): it, and not the person, holds the claim.
pub(crate) fn holder(caller: &Caller) -> ApiResult<ActorId> {
    let client = caller.client_id().ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "no_client",
            "a claim is held by a client, and this request names none",
        )
    })?;
    ActorId::new(client).map_err(|_| ApiError::invalid("the client id cannot hold a claim"))
}

/// Stage that `txn` commits only while the caller holds `claim` (B-3). Without
/// a claim nothing is staged: the caller decides (D-5).
pub(crate) fn guard(
    txn: &mut TxnBuilder,
    caller: &Caller,
    scope: &Scope,
    claim: Option<&ClaimRef>,
) -> ApiResult<()> {
    let Some(claim) = claim else {
        return Ok(());
    };
    let holder = holder(caller)?;
    WorkClaimRepo::stage_guard(txn, scope, &claim.key, (&holder, claim.token), now())?;
    Ok(())
}

/// Commit `txn`. When the store refuses it, say whether the claim was why.
pub(crate) async fn commit(
    api: &Api,
    txn: TxnBuilder,
    caller: &Caller,
    scope: &Scope,
    claim: Option<&ClaimRef>,
) -> ApiResult<()> {
    let done = api.app.store().txn(txn.into_statements()).await;
    told(api, done.map(drop), caller, scope, claim).await
}

/// What a guarded transaction came to, with a lost claim told as such.
///
/// The transaction has already decided; the read here only picks the reason, so
/// a claim that ended between the two is still told as lost. When that read
/// fails, the answer is the store's own refusal.
pub(crate) async fn told<T>(
    api: &Api,
    done: Result<T, Error>,
    caller: &Caller,
    scope: &Scope,
    claim: Option<&ClaimRef>,
) -> ApiResult<T> {
    let error = match done {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if let (Some(claim), Error::Conflict(_)) = (claim, &error) {
        let holder = holder(caller);
        let active = WorkClaimRepo::active(api.app.store(), scope, now()).await;
        if let (Ok(holder), Ok(active)) = (holder, active)
            && !active
                .iter()
                .any(|row| row.key == claim.key && row.holder == holder && row.token == claim.token)
        {
            return Err(lost());
        }
    }
    Err(error.into())
}

/// The parser's own words can repeat what was sent, so they stay out.
pub(crate) fn body<T: DeserializeOwned>(bytes: &Bytes) -> ApiResult<T> {
    serde_json::from_slice(bytes).map_err(|error| {
        ApiError::invalid(format!(
            "the request is malformed at line {}, column {}",
            error.line(),
            error.column()
        ))
    })
}

/// `POST /claims`: 201 with the claim, or 409 naming who holds it.
///
/// # Errors
///
/// 400 for a malformed request, 404 for a scope the caller cannot reach, 429
/// when the scope runs as many claims as it may.
pub async fn take(State(api): State<Api>, caller: Caller, bytes: Bytes) -> ApiResult<Response> {
    let request: TakeRequest = body(&bytes)?;
    let scope = scope_of(caller.sub(), request.work.as_deref(), request.scope)?;
    let holder = holder(&caller)?;
    let store = api.app.store();
    match WorkClaimRepo::take(store, &scope, &request.key, &holder, request.seconds, now()).await? {
        Take::Taken(claim) => {
            Ok((StatusCode::CREATED, Json(ClaimOut::from(claim))).into_response())
        }
        Take::Held(claim) => held(&claim),
        Take::Full => Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_claims",
            "this scope runs as many claims as it may; release one or let one expire",
        )),
    }
}

/// `PATCH /claims`: the claim with its new end and the token it had.
///
/// # Errors
///
/// As [`take`]; 409 when the caller does not hold the claim, 429 when it was
/// renewed a moment ago.
pub async fn renew(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> ApiResult<Json<ClaimOut>> {
    let request: RenewRequest = body(&bytes)?;
    let scope = scope_of(caller.sub(), request.work.as_deref(), request.scope)?;
    let holder = holder(&caller)?;
    let held = (&holder, request.token);
    let store = api.app.store();
    match WorkClaimRepo::renew(store, &scope, &request.key, held, request.seconds, now()).await? {
        Renewal::Renewed(claim) => Ok(Json(claim.into())),
        Renewal::Lost => Err(lost()),
        Renewal::TooSoon => Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "renewed_too_soon",
            "this claim was taken or renewed a moment ago",
        )),
    }
}

/// `DELETE /claims`: 204 when the claim ended by this request.
///
/// # Errors
///
/// As [`take`]; 409 when the caller does not hold the claim.
pub async fn release(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> ApiResult<StatusCode> {
    let request: ReleaseRequest = body(&bytes)?;
    let scope = scope_of(caller.sub(), request.work.as_deref(), request.scope)?;
    let holder = holder(&caller)?;
    let held = (&holder, request.token);
    if WorkClaimRepo::release(api.app.store(), &scope, &request.key, held, now()).await? {
        return Ok(StatusCode::NO_CONTENT);
    }
    Err(lost())
}

/// `GET /claims`: what runs in the scope, and who holds it (B-4).
///
/// # Errors
///
/// 400 for a malformed query, 404 for a scope the caller cannot reach.
pub async fn list(
    State(api): State<Api>,
    caller: Caller,
    request: Result<Query<AgentsQuery>, QueryRejection>,
) -> ApiResult<Json<ClaimsResponse>> {
    let Query(request) = request.map_err(|_| {
        ApiError::invalid("the query of a claim listing names a work or a scope only")
    })?;
    let scope = request.resolve(caller.sub())?;
    let claims = WorkClaimRepo::active(api.app.store(), &scope, now()).await?;
    Ok(Json(ClaimsResponse {
        claims: claims.into_iter().map(ClaimOut::from).collect(),
    }))
}

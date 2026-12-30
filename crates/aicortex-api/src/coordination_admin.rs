//! `/coordination/grants` and the erasure of a request: what the owner of a scope
//! does in person (spec 045 B-3, B-11, D-26, D-30, D-34, D-35).
//!
//! The routes ask for `coordination.admin`. That the caller owns the scope, and is
//! no program, is checked in the store.

use aicortex_store::{
    CoordinationEraser, CoordinationGrants, CoordinationReports, GrantChange, GrantKey,
    RequestErasure, Room,
};
use aicortex_types::{CoordinationRole, RequestId};
use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use rahi_types::{Sub, UnixSeconds};
use serde::{Deserialize, Serialize};

use crate::capture::now;
use crate::coordination::{Refused, body, is_uuid, scope_of, sender};
use crate::coordination_read::{found, named, query, unstored};
use crate::dto::ScopeRef;
use crate::error::ApiError;
use crate::router::{Api, Caller};

/// `GET /coordination/grants`: whose.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantsQuery {
    /// The project of the scope.
    pub project: String,
    /// Its owner; the caller when absent. Nobody else is answered.
    #[serde(default)]
    pub owner: Option<String>,
}

/// `PUT /coordination/grants`: let a subject in, or change its leave to cancel.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantRequest {
    /// The project scope.
    pub scope: ScopeRef,
    /// Who.
    pub subject: String,
    /// The one client it is for; any when absent.
    #[serde(default)]
    pub client: Option<String>,
    /// The part.
    pub role: CoordinationRole,
    /// The repository that a recipient works for.
    #[serde(default)]
    pub repository: Option<String>,
    /// Leave to cancel requests of others.
    #[serde(default)]
    pub may_cancel: bool,
}

/// `DELETE /coordination/grants`: take a part away, named as the list names it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeRequest {
    /// The project scope.
    pub scope: ScopeRef,
    /// Who.
    pub subject: String,
    /// The one client it is for.
    #[serde(default)]
    pub client: Option<String>,
    /// The part.
    pub role: CoordinationRole,
    /// The repository that a recipient works for.
    #[serde(default)]
    pub repository: Option<String>,
}

/// `POST /coordination/requests/{id}/erase`: in which scope.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EraseRequest {
    /// The project scope.
    pub scope: ScopeRef,
}

/// `POST /coordination/reports/remove`: from before when.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveRequest {
    /// The project scope.
    pub scope: ScopeRef,
    /// Only what was recorded before this time.
    pub before: UnixSeconds,
}

/// How much room was made.
#[derive(Serialize)]
pub struct ReportsRemoved {
    /// How many reports lost the bytes they came in, at most 1,000.
    pub removed: u64,
    /// Whether there are more from before that time.
    pub more: bool,
    /// The copies that this does not reach, whether or not there are any.
    pub copies_remain: [&'static str; 2],
}

/// One part that a subject has.
#[derive(Serialize)]
pub struct GrantOut {
    /// Who.
    pub subject: Sub,
    /// The one client it is for; any when absent.
    pub client: Option<String>,
    /// The part.
    pub role: &'static str,
    /// The repository that a recipient works for.
    pub repository: Option<String>,
    /// Whether it may cancel requests of others.
    pub may_cancel: bool,
    /// Who let it in, or changed it last.
    pub granted_by: Sub,
    /// When.
    pub granted: UnixSeconds,
}

/// Every part in a scope.
#[derive(Serialize)]
pub struct GrantsResponse {
    /// At most 256, the most that a scope has.
    pub grants: Vec<GrantOut>,
}

/// What a change to the grants came to.
#[derive(Debug, Serialize)]
pub struct GrantChanged {
    /// Whether anything was written. False when it was like that already.
    pub changed: bool,
}

/// What an erasure came to.
#[derive(Debug, Serialize)]
pub struct RequestErased {
    /// Whether anything was erased now. False when it was gone already.
    pub changed: bool,
    /// Whether the request was open, and is cancelled by this.
    pub cancelled: bool,
    /// The copies that no erasure here reaches, whether or not there are any.
    pub copies_remain: [&'static str; 2],
}

/// Where copies remain after an erasure here, which reaches neither.
const COPIES: [&str; 2] = ["exported archives", "backups"];

fn changed(change: GrantChange) -> Result<Json<GrantChanged>, Refused> {
    let changed = match change {
        GrantChange::Changed => true,
        GrantChange::Unchanged => false,
        GrantChange::Refused(denial) => return Err(denial.into()),
    };
    Ok(Json(GrantChanged { changed }))
}

/// `GET /coordination/grants`: who takes part in the scope.
///
/// # Errors
///
/// 400 for a malformed query, 403 for anybody but the owner of the scope in person.
pub async fn grants(
    State(api): State<Api>,
    caller: Caller,
    asked: Result<Query<GrantsQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let asked = query(asked)?;
    let scope = named(&caller, asked.project, asked.owner)?;
    let read = CoordinationGrants::list(api.app.store(), &scope, &sender(&caller)).await?;
    let grants = found(read)?
        .into_iter()
        .map(|grant| GrantOut {
            subject: grant.key.subject,
            client: grant.key.client,
            role: grant.key.role.label(),
            repository: grant.key.repository,
            may_cancel: grant.may_cancel,
            granted_by: grant.granted_by,
            granted: grant.granted,
        })
        .collect();
    Ok(unstored(Json(GrantsResponse { grants })))
}

/// `PUT /coordination/grants`: 200, and whether that changed anything.
///
/// # Errors
///
/// As [`grants`]; 422 for a name that is refused, for a repository that does not
/// belong to the part, and when the scope has as many grants as it can.
pub async fn grant(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> Result<Json<GrantChanged>, Refused> {
    let sent: GrantRequest = body(&bytes)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    let key = GrantKey {
        subject: Sub::new(sent.subject),
        client: sent.client,
        role: sent.role,
        repository: sent.repository,
    };
    let by = sender(&caller);
    let store = api.app.store();
    changed(CoordinationGrants::grant(store, &scope, &by, &key, sent.may_cancel, now()).await?)
}

/// `DELETE /coordination/grants`: 200, and whether there was such a part.
///
/// # Errors
///
/// As [`grants`].
pub async fn revoke(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> Result<Json<GrantChanged>, Refused> {
    let sent: RevokeRequest = body(&bytes)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    let key = GrantKey {
        subject: Sub::new(sent.subject),
        client: sent.client,
        role: sent.role,
        repository: sent.repository,
    };
    let by = sender(&caller);
    changed(CoordinationGrants::revoke(api.app.store(), &scope, &by, &key, now()).await?)
}

/// `POST /coordination/requests/{id}/erase`: 200, and whether that also cancelled
/// the request.
///
/// # Errors
///
/// 400 for an id that is no UUID, 403 for anybody but the owner of the scope in
/// person, 404 when the scope has no such request.
pub async fn erase(
    State(api): State<Api>,
    caller: Caller,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Json<RequestErased>, Refused> {
    let id = is_uuid(&id)
        .then(|| RequestId::new(id).ok())
        .flatten()
        .ok_or_else(ApiError::request_id)?;
    let sent: EraseRequest = body(&bytes)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    let by = sender(&caller);
    let done = CoordinationEraser::erase(api.app.store(), &scope, &by, &id, now()).await?;
    let (changed, cancelled) = match done {
        RequestErasure::Erased { cancelled } => (true, cancelled),
        RequestErasure::Unchanged => (false, false),
        RequestErasure::Refused(denial) => return Err(denial.into()),
    };
    Ok(Json(RequestErased {
        changed,
        cancelled,
        copies_remain: COPIES,
    }))
}

/// `POST /coordination/reports/remove`: 200, and how many of the oldest reports lost the
/// bytes they came in (D-50). Their lines and what they found stay.
///
/// # Errors
///
/// 403 for anybody but the owner of the scope in person.
pub async fn remove_reports(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> Result<Json<ReportsRemoved>, Refused> {
    let sent: RemoveRequest = body(&bytes)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    let (store, by) = (api.app.store(), sender(&caller));
    match CoordinationReports::make_room(store, &scope, &by, sent.before, now()).await? {
        Room::Made { removed, more } => Ok(Json(ReportsRemoved {
            removed,
            more,
            copies_remain: COPIES,
        })),
        Room::Refused(denial) => Err(denial.into()),
    }
}

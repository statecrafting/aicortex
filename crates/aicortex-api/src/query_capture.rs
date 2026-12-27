//! What a scope's owner decides about keeping its queries, and the step of a
//! search that keeps one (spec 040 B-11, D-29).
//!
//! The routes are a person's, for a scope that person owns. None of them shows
//! a captured query: the answers hold a setting and a count, so nothing here
//! needs 019's envelope.

use std::sync::Arc;
use std::time::Duration;

use aicortex_recall::RecallResult;
use aicortex_store::query_capture::{
    Capture, CaptureSetting, CapturedResult, DEFAULT_RETENTION_DAYS,
};
use aicortex_store::{QueryCaptureRepo, ScrubPattern};
use aicortex_types::Scope;
use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use rahi_store::StoreHandle;
use rahi_types::{Error, UnixSeconds};
use serde::{Deserialize, Serialize};

use crate::capture::now;
use crate::dto::ScopeQuery;
use crate::{Api, ApiError, ApiResult, Caller};

/// How long a search waits for its query to be kept. The search has its answer
/// by then, so a store that is slow to write costs it no more than this.
const PATIENCE: Duration = Duration::from_secs(1);

/// What became of a query of a scope that keeps them, for the cell to count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    /// It was kept.
    Kept,
    /// It holds a credential and was not kept.
    Credential,
    /// It could not be kept. The search was answered all the same.
    Failed,
}

/// The hook of [`QueryCapture::with_hook`].
type Hook = Arc<dyn Fn(CaptureOutcome) + Send + Sync>;

/// How a deployment captures: its own patterns, and what counts the outcomes.
#[derive(Clone, Default)]
pub struct QueryCapture {
    patterns: Arc<[ScrubPattern]>,
    hook: Option<Hook>,
}

impl QueryCapture {
    /// Capture that also removes `patterns` from what it keeps.
    #[must_use]
    pub fn new(patterns: Vec<ScrubPattern>) -> Self {
        Self {
            patterns: patterns.into(),
            hook: None,
        }
    }

    /// The same, calling `hook` once for each query a scope that keeps them
    /// had.
    #[must_use]
    pub fn with_hook(mut self, hook: Hook) -> Self {
        self.hook = Some(hook);
        self
    }

    /// Keep one query, if its scope's owner turned that on. This never fails:
    /// what goes wrong is only counted.
    pub(crate) async fn observe(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        query: &str,
        filter: &impl Serialize,
        result: &RecallResult,
        at: UnixSeconds,
    ) {
        let kept = async {
            if !QueryCaptureRepo::seems_enabled(store, scope).await? {
                return Ok(Capture::Off);
            }
            let results: Vec<CapturedResult> = result
                .memories
                .iter()
                .map(|recalled| CapturedResult {
                    memory_id: recalled.memory_id,
                    rank: recalled.rank,
                    score: recalled.score,
                })
                .collect();
            QueryCaptureRepo::capture(store, scope, query, filter, &results, &self.patterns, at)
                .await
        };
        let outcome = match tokio::time::timeout(PATIENCE, kept).await {
            Ok(Ok(Capture::Off)) => return,
            Ok(Ok(Capture::Kept)) => CaptureOutcome::Kept,
            Ok(Ok(Capture::Credential)) => CaptureOutcome::Credential,
            Ok(Err(_)) | Err(_) => CaptureOutcome::Failed,
        };
        if let Some(hook) = &self.hook {
            hook(outcome);
        }
    }
}

/// The body of `PUT /query-capture`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SettingIn {
    /// Whether queries of the scope are kept.
    pub enabled: bool,
    /// For how many days.
    #[serde(default = "default_days")]
    pub retention_days: u32,
}

const fn default_days() -> u32 {
    DEFAULT_RETENTION_DAYS
}

/// What `GET` and `PUT /query-capture` answer.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct SettingView {
    /// Whether queries of the scope are kept.
    pub enabled: bool,
    /// For how many days.
    pub retention_days: u32,
    /// How many are held.
    pub held: u64,
}

/// What `DELETE /query-capture` answers.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Cleared {
    /// How many were removed.
    pub removed: u64,
}

/// The caller's scope, for a person who owns it.
fn owned(caller: &Caller, scope: Result<Query<ScopeQuery>, QueryRejection>) -> ApiResult<Scope> {
    if caller.is_service() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "interactive_principal_required",
            "whether queries are kept is a person's decision; a client credentials token never \
             makes it",
        ));
    }
    let Query(scope) = scope.map_err(|rejection| ApiError::invalid(rejection.body_text()))?;
    let scope = scope.scope_ref().resolve(caller.sub())?;
    if scope.owner != *caller.sub() {
        // Nobody else gets this far today (020 D-4). A later grant on a scope
        // must not let anyone else decide this.
        return Err(ApiError::not_found());
    }
    Ok(scope)
}

async fn view(api: &Api, scope: &Scope) -> Result<SettingView, Error> {
    let store = api.app.store();
    let setting = QueryCaptureRepo::setting(store, scope).await?;
    Ok(SettingView {
        enabled: setting.enabled,
        retention_days: setting.retention_days,
        held: QueryCaptureRepo::count(store, scope, now()).await?,
    })
}

/// `GET /query-capture`: the scope's setting, and how many queries it holds.
pub async fn show(
    State(api): State<Api>,
    caller: Caller,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
) -> ApiResult<Json<SettingView>> {
    let scope = owned(&caller, scope)?;
    Ok(Json(view(&api, &scope).await?))
}

/// `PUT /query-capture`: turn capture on or off, and say for how long a query
/// is kept.
pub async fn configure(
    State(api): State<Api>,
    caller: Caller,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
    body: Bytes,
) -> ApiResult<Json<SettingView>> {
    let scope = owned(&caller, scope)?;
    let body: SettingIn = serde_json::from_slice(&body)
        .map_err(|error| ApiError::invalid(format!("the setting is malformed: {error}")))?;
    let setting = CaptureSetting {
        enabled: body.enabled,
        retention_days: body.retention_days,
    };
    QueryCaptureRepo::configure(api.app.store(), &scope, setting, caller.sub(), now()).await?;
    Ok(Json(view(&api, &scope).await?))
}

/// `DELETE /query-capture`: remove every query the scope holds (041 B-11). The
/// setting stays.
pub async fn clear(
    State(api): State<Api>,
    caller: Caller,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
) -> ApiResult<Json<Cleared>> {
    let scope = owned(&caller, scope)?;
    let removed = QueryCaptureRepo::clear(api.app.store(), &scope).await?;
    Ok(Json(Cleared { removed }))
}

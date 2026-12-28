//! The routes a scope's owner controls curation with (spec 034 B-7, B-8,
//! B-11, D-30): what is configured, what ran, releasing a held plan, and taking
//! a run back.
//!
//! Every route is a person's, under a prefix the chassis declares for a
//! person's token only, and everything returned is an id, a label, a number or
//! a time, so nothing here needs 019's envelope.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use aicortex_api::capture::now;
use aicortex_api::dto::ScopeQuery;
use aicortex_api::events::{ApiEvent, EventData, scope_label};
use aicortex_api::{Api, ApiError, ApiResult, ApiRoute, ApiScope, Caller};
use aicortex_store::CurationRepo;
use aicortex_store::curation_runs::CurationRun;
use aicortex_store::curation_tables::{Valve, Worker, WorkerConfig};
use aicortex_types::Scope;
use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use serde::{Deserialize, Serialize};

use crate::routes::{body, query, require_person};
use crate::schedule::Scheduler;
use crate::undo::undo;

/// The most runs one page lists.
pub const MAX_RUN_ROWS: u32 = 50;

/// The routes, relative to the API prefix, with the scope that gates each.
pub(crate) fn routes() -> Vec<ApiRoute> {
    vec![
        ApiRoute::new("/curation", ApiScope::MemoryRead, get(show)),
        ApiRoute::new("/curation/budget", ApiScope::MemoryAdmin, put(set_budget)),
        ApiRoute::new(
            "/curation/workers/{worker}",
            ApiScope::MemoryAdmin,
            put(configure),
        ),
        ApiRoute::new(
            "/curation/{run}/release",
            ApiScope::MemoryAdmin,
            post(release),
        ),
        ApiRoute::new(
            "/curation/{run}/undo",
            ApiScope::MemoryAdmin,
            post(take_back),
        ),
    ]
}

/// The thresholds a worker reads and the values each may have.
fn thresholds(worker: Worker) -> &'static [(&'static str, RangeInclusive<i64>)] {
    match worker {
        // The smallest part is never larger than the largest.
        Worker::Atomize => &[
            ("atomize_over_bytes", 200..=1_048_576),
            ("atomize_min_bytes", 1..=200),
            ("atomize_max_bytes", 200..=65_536),
        ],
        Worker::Expire => &[
            ("observation_stale_days", 0..=36_500),
            ("task_stale_days", 0..=36_500),
        ],
        Worker::Consolidate => &[
            ("consolidate_similar_permille", 1..=1000),
            ("consolidate_confirm_permille", 1..=1000),
        ],
        Worker::Digest => &[("digest_period_days", 1..=366)],
        Worker::Enrich => &[],
    }
}

/// A worker's configuration, whole: what is left out takes its default.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct WorkerSettings {
    /// Whether the worker may run.
    pub enabled: bool,
    /// The most memories it retires per window.
    pub retirement_limit: u32,
    /// The window, in seconds.
    pub window_secs: u32,
    /// The most of its own live outputs a window may retire, in percent.
    pub share_percent: u32,
    /// Retirements a window allows whatever that share comes to.
    pub share_floor: u32,
    /// Its own thresholds by name.
    pub thresholds: BTreeMap<String, i64>,
}

impl Default for WorkerSettings {
    fn default() -> Self {
        Self::from(WorkerConfig::default())
    }
}

impl From<WorkerConfig> for WorkerSettings {
    fn from(config: WorkerConfig) -> Self {
        Self {
            enabled: config.enabled,
            retirement_limit: config.valve.retirement_limit,
            window_secs: config.valve.window_secs,
            share_percent: config.valve.share_percent,
            share_floor: config.valve.share_floor,
            thresholds: config.thresholds,
        }
    }
}

/// The body of `PUT /curation/budget`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    /// How many memories the scope's workers may examine per period.
    pub units: u32,
    /// The period, in seconds.
    pub period_secs: u32,
}

/// The routes of a scope's owner who is the operator (043 B-3), for
/// `aicortex_api::operator_router`. Each acts on the caller's own scopes only.
#[must_use]
pub fn operator_routes() -> Vec<ApiRoute> {
    vec![
        ApiRoute::new("/curation", ApiScope::MemoryRead, get(show)),
        ApiRoute::new("/curation/run", ApiScope::MemoryAdmin, post(run_now)),
        ApiRoute::new(
            "/curation/{run}/undo",
            ApiScope::MemoryAdmin,
            post(take_back),
        ),
    ]
}

/// The answer to a pass that was asked for.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct RunNowResponse {
    /// Runs that ended.
    pub ran: u32,
    /// Passes that failed.
    pub failed: u32,
    /// Whether work is left that can be done now.
    pub more: bool,
}

/// `POST /curation/run`: one pass of each worker that the scope enabled.
pub async fn run_now(
    State(api): State<Api>,
    caller: Caller,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
) -> ApiResult<Json<RunNowResponse>> {
    let scope = owned(&caller, scope)?;
    let round = Scheduler::once(api.events.clone(), api.app.store(), &scope, now).await;
    Ok(Json(RunNowResponse {
        ran: round.ran,
        failed: round.failed,
        more: round.more,
    }))
}

/// One run, as `GET /curation` lists it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RunView {
    /// Its id, which `undo` takes, and `release` when it was held.
    pub id: String,
    /// The worker.
    pub worker: &'static str,
    /// `running`, `held`, `completed`, `exhausted` or `failed`.
    pub state: &'static str,
    /// Why it was held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<&'static str>,
    /// Retirements it planned.
    pub planned_retirements: u32,
    /// Retirements it made.
    pub retired: u32,
    /// Outputs it made.
    pub created: u32,
    /// When it started.
    pub started: u64,
}

impl From<CurationRun> for RunView {
    fn from(run: CurationRun) -> Self {
        Self {
            id: run.id,
            worker: run.worker.label(),
            state: run.state.label(),
            hold_reason: run.hold_reason.map(|reason| reason.label()),
            planned_retirements: run.planned_retirements,
            retired: run.retired,
            created: run.created,
            started: run.started.get(),
        }
    }
}

/// The answer to `GET /curation`.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CurationView {
    /// Every worker's configuration, by name.
    pub workers: BTreeMap<&'static str, WorkerSettings>,
    /// The latest runs, newest first, at most [`MAX_RUN_ROWS`].
    pub runs: Vec<RunView>,
}

/// The answer to an undo.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct UndoResponse {
    /// The run.
    pub run: String,
    /// The ledger Decision that records the undo.
    pub decision_id: String,
    /// How many memories came back now.
    pub restored: u32,
    /// How much of what the run had made is taken back now: memories that
    /// expired, and ends that were removed.
    pub withdrawn: u32,
    /// The ids of what stayed as it is.
    pub left: Vec<String>,
}

/// The answer to a release.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ReleaseResponse {
    /// The held run whose plan is admitted once.
    pub run: String,
    /// The ledger Decision that records it.
    pub decision_id: String,
}

/// The caller's scope, for a person who owns it.
fn owned(caller: &Caller, scope: Result<Query<ScopeQuery>, QueryRejection>) -> ApiResult<Scope> {
    require_person(caller)?;
    let scope = query(scope)?.scope_ref().resolve(caller.sub())?;
    if scope.owner != *caller.sub() {
        // Nobody else gets this far today (020 D-4). A later grant on a scope
        // must not open its curation by the way.
        return Err(ApiError::not_found());
    }
    Ok(scope)
}

/// `GET /curation`: the scope's workers and its latest runs.
pub async fn show(
    State(api): State<Api>,
    caller: Caller,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
) -> ApiResult<Json<CurationView>> {
    let scope = owned(&caller, scope)?;
    let store = api.app.store();
    let mut workers = BTreeMap::new();
    for worker in Worker::ALL {
        let config = CurationRepo::config(store, &scope, *worker).await?;
        workers.insert(worker.label(), config.into());
    }
    let runs = CurationRepo::latest_runs(store, &scope, MAX_RUN_ROWS).await?;
    Ok(Json(CurationView {
        workers,
        runs: runs.into_iter().map(RunView::from).collect(),
    }))
}

/// `PUT /curation/workers/{worker}`: replace a worker's configuration (B-8).
///
/// The thresholds are checked here. The valve is checked by
/// [`CurationRepo::configure`], which refuses a window of zero or above
/// `MAX_WINDOW_SECS` and a share above 100 percent before it writes, so every
/// caller is held to the same range; its refusal is a 400 here.
pub async fn configure(
    State(api): State<Api>,
    caller: Caller,
    Path(worker): Path<String>,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
    bytes: Bytes,
) -> ApiResult<Json<WorkerSettings>> {
    let scope = owned(&caller, scope)?;
    let worker = Worker::ALL
        .iter()
        .copied()
        .find(|known| known.label() == worker)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "there is no such curation worker",
            )
        })?;
    let settings: WorkerSettings = body(&bytes, "configuration")?;
    for (name, value) in &settings.thresholds {
        let range = thresholds(worker)
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, range)| range)
            .ok_or_else(|| {
                ApiError::invalid(format!("{} has no threshold {name}", worker.label()))
            })?;
        if !range.contains(value) {
            return Err(ApiError::invalid(format!(
                "{name} must be {} to {}; got {value}",
                range.start(),
                range.end()
            )));
        }
    }
    let config = WorkerConfig {
        enabled: settings.enabled,
        valve: Valve {
            retirement_limit: settings.retirement_limit,
            window_secs: settings.window_secs,
            share_percent: settings.share_percent,
            share_floor: settings.share_floor,
        },
        thresholds: settings.thresholds.clone(),
    };
    CurationRepo::configure(
        api.app.store(),
        &scope,
        worker,
        &config,
        caller.sub(),
        now(),
    )
    .await?;
    let state = if config.enabled {
        "enabled"
    } else {
        "disabled"
    };
    publish(&api, &scope, worker.label(), state);
    Ok(Json(settings))
}

/// `PUT /curation/budget`: what the scope's workers may spend (B-10).
///
/// [`CurationRepo::set_budget`] refuses a period of zero or above
/// `MAX_WINDOW_SECS` before it writes, which is a 400 here. Zero units is a
/// budget that lets nothing run, not one without a limit.
pub async fn set_budget(
    State(api): State<Api>,
    caller: Caller,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
    bytes: Bytes,
) -> ApiResult<StatusCode> {
    let scope = owned(&caller, scope)?;
    let budget: Budget = body(&bytes, "budget")?;
    CurationRepo::set_budget(api.app.store(), &scope, budget.units, budget.period_secs).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /curation/{run}/release`: admit a held plan once (B-11).
pub async fn release(
    State(api): State<Api>,
    caller: Caller,
    Path(run): Path<String>,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
) -> ApiResult<Json<ReleaseResponse>> {
    let scope = owned(&caller, scope)?;
    let decision =
        CurationRepo::release(api.app.store(), &scope, &run, caller.sub(), now()).await?;
    publish(&api, &scope, &run, "released");
    Ok(Json(ReleaseResponse {
        run,
        decision_id: decision.to_string(),
    }))
}

/// `POST /curation/{run}/undo`: take back what a run retired (B-7).
pub async fn take_back(
    State(api): State<Api>,
    caller: Caller,
    Path(run): Path<String>,
    scope: Result<Query<ScopeQuery>, QueryRejection>,
) -> ApiResult<Json<UndoResponse>> {
    let scope = owned(&caller, scope)?;
    let done = undo(api.app.store(), &scope, &run, caller.sub(), now()).await?;
    publish(&api, &scope, &run, "undone");
    Ok(Json(UndoResponse {
        run,
        decision_id: done.decision.to_string(),
        restored: done.restored,
        withdrawn: done.withdrawn,
        left: done.left,
    }))
}

fn publish(api: &Api, scope: &Scope, id: &str, state: &str) {
    api.events.publish(ApiEvent {
        owner: scope.owner.clone(),
        name: "curation",
        data: EventData {
            scope: scope_label(scope),
            id: Some(id.to_owned()),
            state: state.to_owned(),
            reason_code: None,
            counts: None,
        },
    });
}

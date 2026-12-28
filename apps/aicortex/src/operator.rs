//! The operator's view of the deployment (spec 043 B-3): the scopes with their
//! counts, and the work given up.
//!
//! - `GET /operator/scopes?after=&limit=` lists the scopes with counts.
//! - `GET /operator/dead-letters?scope_id=&after=&limit=` lists the dead work of
//!   one scope.
//! - `POST /operator/dead-letters/requeue` puts it back in its queue.
//!
//! - `GET /operator/runs?scope_id=&limit=` lists the latest curation and source
//!   runs of one scope.
//! - `GET /operator/curation`, `POST /operator/curation/run`,
//!   `POST /operator/curation/{run}/undo`, and `/operator/sources/{id}/runs` show
//!   and control the runs of the operator's own scopes. They are the handlers of
//!   the product's API, so another person's scope is a 404 there too.
//! - `POST /operator/scopes/{id}/export` is the archive of one of the operator's
//!   own scopes, and `POST /operator/query-capture/export` its captured queries.
//!
//! - `GET /operator/status` is the privacy state of 041 B-7.
//!
//! The chassis mounts them behind the operator role, so nothing here
//! authenticates anyone. Outside the operator's own scopes no answer holds a
//! memory's text or id, or the name of a scope. A scope that does not exist answers as one with no dead work.

#![forbid(unsafe_code)]

use aicortex_api::dto::ScopeQuery;
use aicortex_api::{Api, ApiResult, ApiRoute, ApiScope, Caller};
use aicortex_store::{
    DeadCounts, MAX_OPERATOR_PAGE, dead_letters, export_queries, requeue_dead_letters, scope_runs,
    scope_summaries,
};
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rahi_edge::{AppState, EdgeResult};
use rahi_types::{EnvReader, Error};
use serde::Deserialize;
use serde_json::{Value, json};

use super::graph_service::EXTRACTOR_VERSION;

/// Names the Decision that records an export of captured queries.
const DECISION_HEADER: &str = "x-aicortex-decision";

/// Entries in an answer when the request does not say.
const fn default_limit() -> u32 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopesQuery {
    after: Option<String>,
    #[serde(default = "default_limit")]
    limit: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeadQuery {
    scope_id: String,
    after: Option<String>,
    #[serde(default = "default_limit")]
    limit: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunsQuery {
    scope_id: String,
    #[serde(default = "default_limit")]
    limit: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequeueRequest {
    scope_id: String,
    /// One piece of work. Without it, every piece that a worker would take, at
    /// most [`MAX_OPERATOR_PAGE`] in a request.
    id: Option<String>,
}

/// Mount the routes onto the operator router the cell builds.
pub fn mount(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/scopes", get(scopes))
        .route("/runs", get(runs))
        .route("/dead-letters", get(dead))
        .route("/dead-letters/requeue", post(requeue))
}

/// The routes that act on runs, for the scopes of the operator who asks (B-3).
///
/// The runner is this surface's own. Runs that write are in the store, so each
/// surface sees and stops those of the other; a dry run is known only to the
/// surface that started it.
pub fn own_runs(state: AppState, env: &dyn EnvReader) -> Router {
    let runner = super::ingest_surface::runner(
        env,
        &super::staging(&state),
        state.kernel().manifest(),
        super::grants().opener.as_ref(),
    );
    let reach = super::egress_status::reach(env, runner.registry());
    let mut routes = aicortex_curate::control::operator_routes();
    routes.extend(aicortex_ingest::routes::routes(runner));
    routes.extend(aicortex_ingest::portable::route::routes());
    routes.push(ApiRoute::new(
        "/query-capture/export",
        ApiScope::MemoryAdmin,
        post(queries),
    ));
    routes.push(ApiRoute::new(
        "/status",
        ApiScope::MemoryRead,
        get(aicortex_api::status::show),
    ));
    let api = Api::new(state)
        .with_events(super::events())
        .with_reach(reach);
    aicortex_api::operator_router(api, routes)
}

/// The captured queries of one of the operator's own scopes, one JSON object to a
/// line (041 B-11).
async fn queries(
    State(api): State<Api>,
    caller: Caller,
    Query(scope): Query<ScopeQuery>,
) -> ApiResult<Response> {
    let scope = scope.scope_ref().resolve(caller.sub())?;
    let now = aicortex_embed::unix_now();
    let (decision, rows) = export_queries(api.app.store(), &scope, caller.sub(), now).await?;
    let mut lines = String::new();
    for row in &rows {
        let line = serde_json::to_string(row)
            .map_err(|_| Error::Integrity("a captured query does not serialize".to_owned()))?;
        lines.push_str(&line);
        lines.push('\n');
    }
    let headers = [
        (header::CONTENT_TYPE.as_str(), "application/x-ndjson"),
        (
            header::CONTENT_DISPOSITION.as_str(),
            "attachment; filename=\"aicortex-queries.ndjson\"",
        ),
        (header::CACHE_CONTROL.as_str(), "no-store"),
        (DECISION_HEADER, decision.as_str()),
    ];
    Ok((headers, lines).into_response())
}

async fn runs(
    State(state): State<AppState>,
    Query(query): Query<RunsQuery>,
) -> EdgeResult<Json<Value>> {
    let found = scope_runs(state.store(), &query.scope_id, query.limit).await?;
    Ok(Json(json!({
        "scope_id": query.scope_id,
        "curation": found.curation,
        "sources": found.sources,
    })))
}

/// The id to continue after, when the page is full.
fn next(count: usize, limit: u32, last: Option<&String>) -> Option<&String> {
    last.filter(|_| u32::try_from(count).is_ok_and(|count| count == limit))
}

async fn scopes(
    State(state): State<AppState>,
    Query(query): Query<ScopesQuery>,
) -> EdgeResult<Json<Value>> {
    let found = scope_summaries(state.store(), query.after.as_deref(), query.limit).await?;
    let last = found.last().map(|scope| &scope.scope_id);
    Ok(Json(json!({
        "next": next(found.len(), query.limit, last),
        "scopes": found,
    })))
}

async fn dead(
    State(state): State<AppState>,
    Query(query): Query<DeadQuery>,
) -> EdgeResult<Json<Value>> {
    let found = dead_letters(
        state.store(),
        &query.scope_id,
        EXTRACTOR_VERSION,
        query.after.as_deref(),
        query.limit,
    )
    .await?;
    let last = found.last().map(|letter| &letter.id);
    Ok(Json(json!({
        "scope_id": query.scope_id,
        "next": next(found.len(), query.limit, last),
        "dead_letters": found,
    })))
}

async fn requeue(
    State(state): State<AppState>,
    Json(request): Json<RequeueRequest>,
) -> EdgeResult<Json<Value>> {
    let requeued = requeue_dead_letters(
        state.store(),
        &request.scope_id,
        EXTRACTOR_VERSION,
        request.id.as_deref(),
        aicortex_embed::unix_now(),
    )
    .await?;
    Ok(Json(json!({
        "scope_id": request.scope_id,
        "requeued": requeued,
        "limit": MAX_OPERATOR_PAGE,
        "dead_letters": DeadCounts::read(state.store(), &request.scope_id).await?,
    })))
}

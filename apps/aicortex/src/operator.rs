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
//!
//! The chassis mounts them behind the operator role, so nothing here
//! authenticates anyone. No answer holds a memory's text or id, or the name of a
//! scope. A scope that does not exist answers as one with no dead work.

#![forbid(unsafe_code)]

use aicortex_api::Api;
use aicortex_store::{
    DeadCounts, MAX_OPERATOR_PAGE, dead_letters, requeue_dead_letters, scope_runs, scope_summaries,
};
use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use rahi_edge::{AppState, EdgeResult};
use rahi_types::EnvReader;
use serde::Deserialize;
use serde_json::{Value, json};

use super::graph_service::EXTRACTOR_VERSION;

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
    let mut routes = aicortex_curate::control::operator_routes();
    routes.extend(aicortex_ingest::routes::routes(runner));
    let api = Api::new(state).with_events(super::events());
    aicortex_api::operator_router(api, routes)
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

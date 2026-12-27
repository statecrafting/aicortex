//! The operator's route of spec 014 B-12.
//!
//! `POST /operator/erasure/reconcile` holds one scope to the erasure rules in
//! force. With `dry_run: true` it answers the counts and changes nothing. With
//! `vectors: true` the vector of every entity goes too, if anything of the scope
//! was erased.
//!
//! The chassis mounts it behind the operator role, so nothing here
//! authenticates anyone. The answer holds counts and the id of the Decision:
//! never a name, a word, or the id of a memory. A scope that does not exist
//! answers as one with nothing to do.

#![forbid(unsafe_code)]

use aicortex_store::{Authority, Eraser, ReasonCode};
use axum::extract::{Extension, State};
use axum::routing::post;
use axum::{Json, Router};
use rahi_edge::{AppState, EdgeError, EdgeResult};
use rahi_types::{Error, Principal};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    scope_id: String,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    vectors: bool,
}

/// Mount the route onto the operator router the cell builds.
pub fn mount(router: Router<AppState>) -> Router<AppState> {
    router.route("/erasure/reconcile", post(reconcile))
}

async fn reconcile(
    State(state): State<AppState>,
    operator: Option<Extension<Principal>>,
    Json(request): Json<Request>,
) -> EdgeResult<Json<Value>> {
    // The chassis refuses a request without a principal before this.
    let Some(Extension(operator)) = operator else {
        return Err(EdgeError(Error::Unauthorized(
            "a person asks for this".to_owned(),
        )));
    };
    let scope = request.scope_id;
    let eraser = Eraser::new();
    let done = if request.dry_run {
        eraser
            .reconcile_dry_run(state.store(), &scope, request.vectors)
            .await?
    } else {
        let authority = Authority::of(operator.sub).because(ReasonCode::ErasureReconcile.label());
        eraser
            .reconcile(
                state.store(),
                &scope,
                &authority,
                request.vectors,
                aicortex_embed::unix_now(),
            )
            .await?
    };
    Ok(Json(json!({
        "dry_run": request.dry_run,
        "scope_id": scope,
        "counts": done.counts,
        "remaining": done.remaining,
        "entity_vectors": done.entity_vectors,
        "decision": done.decision.as_ref().map(|id| id.as_str()),
    })))
}

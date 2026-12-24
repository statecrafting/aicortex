//! The embedding operator surface (spec 015 B-4, B-9).
//!
//! The chassis mounts these routes under `/operator` behind the operator
//! role, so no handler here authenticates anyone. They are glue: each one
//! decodes a request, calls a function of `aicortex-embed`, and returns the
//! chassis's one error mapping.
//!
//! - `GET  /embedding/status?scope_id=` the preflight report for one scope.
//! - `POST /embedding/activate` check the manifest ceiling, resolve the
//!   configured provider, and make its model the active revision.
//! - `POST /embedding/reembed` stage one bounded re-embedding pass, or with
//!   `dry_run: true` preview the whole scope's (spec 049 B-2). A remote pass
//!   takes `cost_cap_micros` and `currency` (049 B-4).
//! - `POST /embedding/drop` drop an inactive revision once coverage is full.
//!
//! The worker is not started here. `embedding_service` mounts it as a managed
//! service of `aicortex serve` (rahi spec 047, D-25), and `embedding_preflight`
//! contributes `app.embedding` to `aicortex preflight` (rahi spec 049). These
//! routes remain the scope-bound view of one scope (D-18).

#![forbid(unsafe_code)]

use std::sync::Arc;

use aicortex_embed::{
    CostEstimate, EMBEDDING_SERVICE, EmbeddingConfig, EmbeddingPreflight, NoTransport,
    ReembeddingPreview, default_chunker, operator, unix_now,
};
use aicortex_store::{CAP_REACHED, EmbeddingSpendRepo};
use axum::extract::{Extension, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use rahi_edge::{AppState, EdgeError, EdgeResult};
use rahi_kernel::{CapabilityKind, Egress, Governed};
use rahi_types::{EnvReader, Error, Principal, Sub};
use serde::Deserialize;
use serde_json::{Value, json};

/// The operator subject recorded against egress admission at activation.
const OPERATOR_ACTOR: &str = "aicortex-operator";

/// The re-embedding batch a request without a `limit` stages.
const DEFAULT_REEMBED_LIMIT: u32 = 100;

/// What a cap does not bound (049 B-5), said wherever a cap is shown.
const EXPOSURE: &str = "the cap bounds what is sent at the declared maximum price; \
    a provider that bills more can pass it by the excess on batches already sent";
const _: () = assert!(DEFAULT_REEMBED_LIMIT <= aicortex_embed::MAX_REEMBED_BATCH);

/// What the operator routes close over.
///
/// The configuration is read once, when the router is built, and a malformed
/// one is held as text so each route can answer with it instead of the
/// process refusing to build a router (a `Cell` cannot fail there).
#[derive(Clone, Debug)]
pub struct Embedding {
    app: AppState,
    config: Arc<Result<EmbeddingConfig, String>>,
}

impl Embedding {
    /// Build the surface state from the chassis state and an environment.
    #[must_use]
    pub fn new(app: AppState, env: &dyn EnvReader) -> Self {
        Self {
            app,
            config: Arc::new(EmbeddingConfig::from_env(env).map_err(|error| error.to_string())),
        }
    }

    fn config(&self) -> Result<&EmbeddingConfig, Error> {
        self.config
            .as_ref()
            .as_ref()
            .map_err(|message| Error::Config(message.clone()))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeQuery {
    scope_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReembedRequest {
    scope_id: String,
    cursor: Option<String>,
    limit: Option<u32>,
    #[serde(default)]
    dry_run: bool,
    /// The total a remote pass may cost: a whole number, so nothing that is
    /// negative or not finite is one.
    cost_cap_micros: Option<u64>,
    currency: Option<String>,
}

impl ReembedRequest {
    fn cap(&self) -> Result<Option<operator::CostCap>, Error> {
        match (self.cost_cap_micros, &self.currency) {
            (None, None) => Ok(None),
            (Some(micros), Some(currency)) => Ok(Some(operator::CostCap {
                micros,
                currency: currency.clone(),
            })),
            _ => Err(Error::Validation(
                "a cost cap is cost_cap_micros with its currency".to_owned(),
            )),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DropRequest {
    scope_id: String,
    revision: u32,
}

/// Add the embedding routes to `router`.
pub fn mount(router: Router<Embedding>) -> Router<Embedding> {
    router
        .route("/embedding/status", get(status))
        .route("/embedding/activate", post(activate))
        .route("/embedding/reembed", post(reembed))
        .route("/embedding/drop", post(drop_revision))
}

async fn status(
    State(embedding): State<Embedding>,
    Query(query): Query<ScopeQuery>,
) -> EdgeResult<Json<Value>> {
    let report =
        EmbeddingPreflight::read(embedding.app.store(), &query.scope_id, unix_now()).await?;
    let spend = EmbeddingSpendRepo::new()
        .statuses(embedding.app.store(), &query.scope_id)
        .await?;
    Ok(Json(json!({
        "active": report.active.as_ref().map(|model| json!({
            "model_id": model.model_id.as_str(),
            "revision": model.revision,
            "dims": model.dims,
            "normalized": model.normalized,
        })),
        "queue": {
            "pending": report.queue.pending,
            "held": report.queue.held,
            "dead": report.queue.dead,
            "quarantined": report.queue.quarantined,
            "oldest_pending_age_seconds": report.queue.oldest_pending_age_seconds,
        },
        "coverage": report.coverage.iter().map(|item| json!({
            "revision": item.revision,
            "embedded": item.embedded,
            "total": item.total,
        })).collect::<Vec<_>>(),
        "remote_passes": spend.iter().map(|pass| json!({
            "revision": pass.revision,
            "currency": pass.currency,
            "authorized_micros": pass.authorized_micros,
            "spent_micros": pass.spent_micros,
            "remaining_micros": pass.remaining_micros,
            "overrun_micros": pass.overrun_micros,
            "paused": pass.paused,
            "state": if pass.paused { CAP_REACHED } else { "open" },
            "exposure": EXPOSURE,
        })).collect::<Vec<_>>(),
        "live_memories": report.live_memories,
        "warning": report.readiness_warning(),
    })))
}

async fn activate(State(embedding): State<Embedding>) -> EdgeResult<Json<Value>> {
    let config = embedding.config()?;
    if matches!(config, EmbeddingConfig::Remote(_)) {
        // The ceiling check still runs first so a missing grant is named,
        // then the absent transport is reported rather than activating a
        // model nothing can call.
        config.check(embedding.app.kernel().manifest())?;
        return Err(EdgeError(Error::Config(
            "this build links no remote embedding transport".to_owned(),
        )));
    }
    let egress = Governed::new(
        embedding.app.kernel(),
        EMBEDDING_SERVICE,
        CapabilityKind::HttpEgress,
        "*",
        Egress,
    )
    .ok();
    let activation = operator::activate_configured(
        config,
        embedding.app.kernel().manifest(),
        egress.as_ref(),
        &Sub::new(OPERATOR_ACTOR),
        NoTransport,
        embedding.app.store(),
        unix_now(),
    )
    .await?;
    Ok(Json(json!({
        "model_id": activation.model.model_id.as_str(),
        "revision": activation.model.revision,
        "changed": activation.changed,
    })))
}

async fn reembed(
    State(embedding): State<Embedding>,
    operator: Option<Extension<Principal>>,
    Json(request): Json<ReembedRequest>,
) -> EdgeResult<Json<Value>> {
    if request.dry_run {
        if request.cursor.is_some()
            || request.limit.is_some()
            || request.cost_cap_micros.is_some()
            || request.currency.is_some()
        {
            return Err(EdgeError(Error::Validation(
                "a dry run previews the whole scope and takes no cursor, limit or cap".to_owned(),
            )));
        }
        // The chunker is the one the worker is mounted with.
        let preview = operator::preview_scope(
            embedding.app.store(),
            embedding.config()?,
            &default_chunker()?,
            &request.scope_id,
        )
        .await?;
        return Ok(Json(preview_body(&preview)));
    }
    let cap = request.cap()?;
    let approved = match (&cap, &operator) {
        (None, _) => None,
        (Some(cap), Some(Extension(principal))) => Some((cap, &principal.sub)),
        // The chassis refuses a request without a principal before this.
        (Some(_), None) => {
            return Err(EdgeError(Error::Unauthorized(
                "a cost cap is approved by a person".to_owned(),
            )));
        }
    };
    let batch = operator::request_pass(
        embedding.app.store(),
        embedding.config()?,
        &default_chunker()?,
        (
            &request.scope_id,
            request.cursor.as_deref(),
            request.limit.unwrap_or(DEFAULT_REEMBED_LIMIT),
        ),
        approved,
        unix_now(),
    )
    .await?;
    Ok(Json(json!({
        "staged": batch.staged,
        "cursor": batch.cursor.map(|id| id.to_string()),
        "more": batch.more,
    })))
}

/// The dry-run response: counts, and the estimate or `pricing unknown`.
fn preview_body(preview: &ReembeddingPreview) -> Value {
    let (pricing, micros, currency, reason) = match &preview.cost {
        CostEstimate::Local => ("local", Some(0), None, None),
        CostEstimate::Declared { micros, currency } => {
            ("declared", Some(*micros), Some(currency), None)
        }
        CostEstimate::Unknown { reason } => ("pricing unknown", None, None, Some(reason)),
    };
    json!({
        "dry_run": true,
        "scope_id": preview.scope_id,
        "target": {
            "model_id": preview.target.model_id.as_str(),
            "revision": preview.target.revision,
        },
        "memories": preview.memories,
        "refused_memories": preview.refused_memories,
        "chunks": preview.chunks,
        "embedded_chunks": preview.embedded_chunks,
        "chunks_to_embed": preview.chunks_to_embed,
        "estimated_input_tokens": preview.input_tokens,
        "pricing": pricing,
        "pricing_unknown_reason": reason,
        "estimated_cost_micros": micros,
        "currency": currency,
        "exposure": currency.map(|_| EXPOSURE),
    })
}

async fn drop_revision(
    State(embedding): State<Embedding>,
    Json(request): Json<DropRequest>,
) -> EdgeResult<Json<Value>> {
    operator::drop_revision(embedding.app.store(), &request.scope_id, request.revision).await?;
    Ok(Json(json!({ "dropped": request.revision })))
}

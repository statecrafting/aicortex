//! The operator verbs of spec 015 B-9, as plain functions.
//!
//! The application mounts them on its operator surface, which the chassis
//! puts behind the operator role. Each takes the scope it acts on
//! explicitly: the pipeline holds no scope inventory (D-17, D-18), so an
//! operator names the scope, and a pass over many scopes is many calls.

use aicortex_store::{Approval, Authorized, EmbeddingSpendRepo, ReadStore, ScopeRepo, SpendStatus};
use aicortex_types::MemoryId;
use rahi_kernel::{Egress, Governed, Manifest};
use rahi_store::StoreHandle;
use rahi_types::{Error, Sub, UnixSeconds};

use crate::activation::{Activation, activate_provider};
use crate::chunk::Chunker;
use crate::config::EmbeddingConfig;
use crate::preview::{CostEstimate, ReembeddingPreview, preview_reembedding};
use crate::registry::{ModelRegistry, ModelRevision};
use crate::remote::EmbeddingTransport;
use crate::worker::{MAX_REEMBED_BATCH, ReembeddingBatch, stage_reembedding_batch};

/// Check the configuration against the manifest ceiling, resolve the
/// provider, and make its model the active revision.
///
/// The ceiling is checked first, so a remote provider whose host is absent
/// from the manifest is refused before any artifact is read or any row is
/// written (B-6).
///
/// # Errors
///
/// [`Error::Config`] when no provider is configured; [`Error::Denied`] from
/// the ceiling check; artifact, egress, or store errors from boot and
/// activation.
pub async fn activate_configured<T: EmbeddingTransport>(
    config: &EmbeddingConfig,
    manifest: &Manifest,
    egress: Option<&Governed<Egress>>,
    actor: &Sub,
    transport: T,
    store: &StoreHandle,
    now: UnixSeconds,
) -> Result<Activation, Error> {
    config.check(manifest)?;
    let provider = config
        .boot(egress, actor, transport)
        .await?
        .ok_or_else(|| Error::Config("no embedding provider is configured".to_owned()))?;
    activate_provider(store, &provider, now).await
}

/// Stage one bounded re-embedding pass over `scope_id` for the active
/// revision, resuming after `cursor`.
///
/// Repeat with the returned cursor while `more` is true. The pass is
/// idempotent: staging a memory that already has its job is a no-op.
///
/// # Errors
///
/// [`Error::Conflict`] when no model is active; [`Error::Validation`] for a
/// cursor that is not a memory id; store errors; [`Error::Config`] for a
/// limit outside `1..=`[`MAX_REEMBED_BATCH`](crate::worker::MAX_REEMBED_BATCH).
pub async fn reembed_scope(
    store: &StoreHandle,
    scope_id: &str,
    cursor: Option<&str>,
    limit: u32,
    now: UnixSeconds,
) -> Result<ReembeddingBatch, Error> {
    let active = ModelRegistry::active(store)
        .await?
        .ok_or_else(|| Error::Conflict("no embedding model is active".to_owned()))?;
    stage_reembedding_batch(store, scope_id, &active, memory_id(cursor)?, limit, now).await
}

fn memory_id(cursor: Option<&str>) -> Result<Option<MemoryId>, Error> {
    cursor
        .map(|raw| {
            raw.parse()
                .map_err(|_| Error::Validation(format!("cursor {raw:?} is not a memory id")))
        })
        .transpose()
}

/// What an operator approves for a remote pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CostCap {
    /// The total the pass may cost, over every authorization of it.
    pub micros: u64,
    /// The currency, which must be that of the declared price.
    pub currency: String,
}

/// Ask for a pass over `scope_id` with the configured provider (spec 049 B-1,
/// B-3, B-4, B-6), and return what [`reembed_scope`] staged.
///
/// A provider in this process takes no cap. With a remote one, a request with a
/// cap previews the pass, records the authorization or raise with its Decision,
/// and then stages. A request without a cap only goes on with a pass that has
/// an authorization in the provider's currency, so nothing is staged that
/// nobody approved.
///
/// # Errors
///
/// [`Error::Validation`] for a cap of zero, in another currency, or given to a
/// provider that takes none; [`Error::Conflict`] for a remote pass without an
/// authorization, for unknown pricing, and for a cap that does not exceed the
/// authorized total; [`Error::NotFound`] for an unknown scope; those of
/// [`reembed_scope`].
pub async fn request_pass(
    store: &StoreHandle,
    config: &EmbeddingConfig,
    chunker: &Chunker,
    pass: (&str, Option<&str>, u32),
    cap: Option<(&CostCap, &Sub)>,
    now: UnixSeconds,
) -> Result<ReembeddingBatch, Error> {
    let (scope_id, cursor, limit) = pass;
    let EmbeddingConfig::Remote(remote) = config else {
        if cap.is_some() {
            return Err(Error::Validation(
                "the configured provider costs nothing and takes no cap".to_owned(),
            ));
        }
        return reembed_scope(store, scope_id, cursor, limit, now).await;
    };
    let cursor = memory_id(cursor)?;
    if limit == 0 || limit > MAX_REEMBED_BATCH {
        return Err(Error::Config(format!(
            "re-embedding batch limit must be in 1..={MAX_REEMBED_BATCH}"
        )));
    }
    // Read once: what is staged is staged for the revision that was approved,
    // also when another model becomes active meanwhile.
    let active = ModelRegistry::active(store)
        .await?
        .ok_or_else(|| Error::Conflict("no embedding model is active".to_owned()))?;
    let price = remote
        .batch_price()
        .map_err(|why| Error::Conflict(format!("pricing unknown: {why}")))?;
    let Some((cap, by)) = cap else {
        // The worker would hold what is staged under a cap in another currency.
        let status = EmbeddingSpendRepo::new()
            .status(store, scope_id, active.revision)
            .await?;
        if status.is_none_or(|status| status.currency != price.maximum.currency) {
            return Err(Error::Conflict(format!(
                "a remote re-embedding pass needs a total cost cap in {}",
                price.maximum.currency
            )));
        }
        return stage_reembedding_batch(store, scope_id, &active, cursor, limit, now).await;
    };
    if cap.micros == 0 || cap.currency != price.maximum.currency {
        return Err(Error::Validation(format!(
            "a cost cap must be above zero and in {}",
            price.maximum.currency
        )));
    }
    let scope = ScopeRepo::by_id(store, scope_id)
        .await?
        .ok_or_else(|| Error::NotFound("no such scope".to_owned()))?
        .scope;
    let preview = preview_reembedding(store, config, chunker, scope_id, &active).await?;
    let approval = approval(&active, &preview, cap, by)?;
    let authorized = EmbeddingSpendRepo::new()
        .approve(store, &scope, &approval, now)
        .await?;
    if let Authorized::Refused(status) = authorized {
        return Err(not_a_raise(&status));
    }
    stage_reembedding_batch(store, scope_id, &active, cursor, limit, now).await
}

fn approval(
    active: &ModelRevision,
    preview: &ReembeddingPreview,
    cap: &CostCap,
    by: &Sub,
) -> Result<Approval, Error> {
    let estimated_micros = match &preview.cost {
        CostEstimate::Declared { micros, .. } => *micros,
        CostEstimate::Local => 0,
        CostEstimate::Unknown { reason } => {
            return Err(Error::Conflict(format!("pricing unknown: {reason}")));
        }
    };
    Ok(Approval {
        by: by.clone(),
        model_id: active.model_id.as_str().to_owned(),
        revision: active.revision,
        cap_micros: cap.micros,
        currency: cap.currency.clone(),
        memories: preview.memories,
        chunks_to_embed: preview.chunks_to_embed,
        input_tokens: preview.input_tokens,
        estimated_micros,
    })
}

fn not_a_raise(status: &SpendStatus) -> Error {
    Error::Conflict(format!(
        "the cap must exceed the authorized total of {} {} micro-units, of which {} are spent",
        status.authorized_micros, status.currency, status.spent_micros
    ))
}

/// Preview the re-embedding of all of `scope_id` for the active revision
/// (spec 049 B-2): counts and estimated cost, with no provider call, no
/// write, and nothing enqueued.
///
/// # Errors
///
/// [`Error::Conflict`] when no model is active; the errors of
/// [`preview_reembedding`].
pub async fn preview_scope(
    store: &impl ReadStore,
    config: &EmbeddingConfig,
    chunker: &Chunker,
    scope_id: &str,
) -> Result<ReembeddingPreview, Error> {
    let active = ModelRegistry::active(store)
        .await?
        .ok_or_else(|| Error::Conflict("no embedding model is active".to_owned()))?;
    preview_reembedding(store, config, chunker, scope_id, &active).await
}

/// Drop one inactive revision's vectors and chunks for `scope_id`, once the
/// active revision covers every live memory in it.
///
/// # Errors
///
/// [`Error::Conflict`] when the revision is active, unknown, or coverage is
/// incomplete; store errors.
pub async fn drop_revision(
    store: &StoreHandle,
    scope_id: &str,
    revision: u32,
) -> Result<(), Error> {
    ModelRegistry::drop_revision(store, scope_id, revision).await
}

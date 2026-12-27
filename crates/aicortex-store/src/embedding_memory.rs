//! Scoped memory access needed by the embedding pipeline (spec 015).
//!
//! SQL naming the `memory` table stays in the storage crate so the scope
//! predicate ratchet of spec 012 covers every such statement. The embedding
//! crate receives decoded records, bounded identifiers, and aggregates only.

use std::future::Future;

use aicortex_types::{Memory, MemoryId};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{ProcessingKey, ReceiptKey, Statement, StoreHandle, TxnBuilder, Value, Work};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::decision_outbox::DecisionOutbox;
use crate::scope_repo::seconds_to_sql;

/// Rahi processing namespace holding embedding jobs.
pub const EMBEDDING_NAMESPACE: &str = "aicortex.memory";

/// Rahi processor name holding embedding jobs.
pub const EMBEDDING_PROCESSOR: &str = "embed";

/// The model identity needed to stage embedding work without depending on
/// the embedding crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveEmbedding {
    /// Configured provider model identity.
    pub model_id: String,
    /// Monotonic model configuration revision.
    pub revision: u32,
}

/// The Decision kind of a first activation (015 B-11).
pub const KIND_FIRST_ACTIVATION: &str = "embedding.first_activation";

/// The model a deployment starts with (015 B-11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirstModel {
    /// Configured provider model identity.
    pub model_id: String,
    /// Vector width.
    pub dims: u16,
    /// Whether the vectors are L2-normalized.
    pub normalized: bool,
    /// SHA-256 of the weights, lowercase hex.
    pub weights_sha256: String,
    /// SHA-256 of the tokenizer, lowercase hex.
    pub tokenizer_sha256: String,
}

/// Make `model` revision 1 and active, if this store has never had a model
/// revision and holds no vector. Answers whether it did.
///
/// The condition is part of the write, and the store orders the writes, so of
/// two nodes that start together one activates. The Decision commits with the
/// row and only with it.
///
/// # Errors
///
/// Store errors.
pub async fn activate_first_model(
    store: &StoreHandle,
    model: &FirstModel,
    actor: &Sub,
    now: UnixSeconds,
) -> Result<bool, Error> {
    let decision = Decision::new(
        DecisionId::new(format!("{KIND_FIRST_ACTIVATION}-{}", MemoryId::now_v7())),
        DecisionKind::new(KIND_FIRST_ACTIVATION),
        actor.clone(),
        Outcome::Allow,
        "the configured local model is the first of this store",
    )
    .with_payload(serde_json::json!({
        "model_id": model.model_id,
        "revision": 1,
        "dims": model.dims,
        "normalized": model.normalized,
        "weights_sha256": model.weights_sha256,
        "tokenizer_sha256": model.tokenizer_sha256,
    }));
    let results = store
        .txn(vec![
            Statement::with_params(
                "INSERT INTO embedding_model
                 (model_id, revision, dims, normalized, first_seen, active)
                 SELECT ?1, 1, ?2, ?3, ?4, 1
                 WHERE NOT EXISTS (SELECT 1 FROM embedding_model)
                   AND NOT EXISTS (SELECT 1 FROM embedding)",
                vec![
                    Value::from(model.model_id.as_str()),
                    Value::Integer(i64::from(model.dims)),
                    Value::from(model.normalized),
                    Value::Integer(seconds_to_sql(now)),
                ],
            ),
            DecisionOutbox::stage_deployment_if_changed(&decision, now)?,
        ])
        .await?;
    Ok(results
        .first()
        .is_some_and(|result| result.rows_affected > 0))
}

/// One memory as observed by a worker through the leader.
#[derive(Clone, Debug, PartialEq)]
pub struct EmbeddingMemory {
    /// The durable memory record, decoded only while the row is live.
    pub memory: Option<Memory>,
    /// The indexed status column used by worker lifecycle decisions.
    pub status: String,
}

/// Queue aggregates whose classification depends on memory lifecycle state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmbeddingQueueCounts {
    /// Pending, claimed, or retrying work, without what is held.
    pub pending: i64,
    /// Work that waits because nothing may be spent on it (049 B-5).
    pub held: i64,
    /// Terminal work not currently held for quarantine review.
    pub dead: i64,
    /// Terminal work held for quarantine review.
    pub quarantined: i64,
    /// Creation time of the oldest unfinished item that is not held.
    pub oldest_pending_created_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct MemoryRow {
    record: String,
    status: String,
}

#[derive(Debug, Deserialize)]
struct IdRow {
    id: String,
}

/// A store that can only be read.
///
/// The product preflight runs against the chassis's read-only store view,
/// which offers queries and nothing else (rahi spec 049 B-3). The report
/// readers take this trait instead of a [`StoreHandle`] so the same
/// statements serve the worker, the operator routes, the metrics collector,
/// and preflight, and so a reader cannot write by construction.
pub trait ReadStore: Send + Sync {
    /// Read the local replica.
    ///
    /// # Errors
    ///
    /// Store errors.
    fn query<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        values: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<T>, Error>> + Send;

    /// Read through the leader.
    ///
    /// # Errors
    ///
    /// Store errors.
    fn query_consistent<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        values: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<T>, Error>> + Send;
}

impl ReadStore for StoreHandle {
    fn query<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        values: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<T>, Error>> + Send {
        Self::query(self, sql, values)
    }

    fn query_consistent<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        values: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<T>, Error>> + Send {
        Self::query_consistent(self, sql, values)
    }
}

/// Scope keys in ascending order, strictly after `after`, at most `limit`.
///
/// This reads the `scope` table, never `memory`, and returns keys only: it
/// is the inventory an operator-wide aggregate walks (D-18, D-28), so the
/// per-scope statements that follow keep their scope predicate. No tenant
/// surface calls it.
///
/// # Errors
///
/// Store errors.
pub async fn scope_keys_after(
    store: &impl ReadStore,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<String>, Error> {
    let rows: Vec<ScopeKeyRow> = store
        .query(
            "SELECT scope_id FROM scope WHERE scope_id > ?1 ORDER BY scope_id LIMIT ?2",
            vec![
                Value::from(after.unwrap_or("")),
                Value::Integer(i64::from(limit)),
            ],
        )
        .await?;
    Ok(rows.into_iter().map(|row| row.scope_id).collect())
}

#[derive(Debug, Deserialize)]
struct ScopeKeyRow {
    scope_id: String,
}

#[derive(Debug, Deserialize)]
struct CountRow {
    count: i64,
}

#[derive(Debug, Deserialize)]
struct CoverageRow {
    revision: i64,
    embedded: i64,
}

#[derive(Debug, Deserialize)]
struct QueueRow {
    pending: i64,
    held: i64,
    dead: i64,
    quarantined: i64,
    oldest_pending_created_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ActiveEmbeddingRow {
    model_id: String,
    revision: i64,
}

/// Rahi processor partition for one model revision.
#[must_use]
pub fn embedding_processor(revision: u32) -> String {
    format!("{EMBEDDING_PROCESSOR}.r{revision}")
}

/// Read the active embedding model through the leader.
///
/// # Errors
///
/// Store errors, a missing active model, or an invalid stored revision.
pub async fn active_embedding(store: &StoreHandle) -> Result<ActiveEmbedding, Error> {
    EmbeddingTarget::observe(store)
        .await?
        .active
        .ok_or_else(|| {
            Error::Config("no active embedding model; activate one before capture".to_owned())
        })
}

/// The embedding model a memory write stages its work for (B-1).
///
/// Every insert into `memory` takes one of these, so no call site can write
/// a memory without deciding what its embedding work is. The value is the
/// caller's observation of the registry, and the statements it stages turn
/// that observation into a commit-time condition: with a model active, the
/// write stages that revision's job and aborts if activation moved; with no
/// model active, the write stages no job and aborts if one became active.
/// A memory therefore never commits next to an active model without its
/// job. Memories written while no model is active are covered by the
/// re-embedding pass that follows activation (B-9).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbeddingTarget {
    active: Option<ActiveEmbedding>,
}

impl EmbeddingTarget {
    /// Read the registry through the leader.
    ///
    /// # Errors
    ///
    /// Store errors, or an invalid stored revision.
    pub async fn observe(store: &StoreHandle) -> Result<Self, Error> {
        let rows: Vec<ActiveEmbeddingRow> = store
            .query_consistent(
                "SELECT model_id, revision FROM embedding_model WHERE active = 1",
                vec![],
            )
            .await?;
        let active = rows
            .into_iter()
            .next()
            .map(|row| {
                Ok::<_, Error>(ActiveEmbedding {
                    model_id: row.model_id,
                    revision: u32::try_from(row.revision).map_err(|_| {
                        Error::Integrity("active model revision is outside u32".to_owned())
                    })?,
                })
            })
            .transpose()?;
        Ok(Self { active })
    }

    /// A target that expects no model to be active at commit.
    #[must_use]
    pub const fn none() -> Self {
        Self { active: None }
    }

    /// A target that expects `model` to be active at commit.
    #[must_use]
    pub const fn active(model: ActiveEmbedding) -> Self {
        Self {
            active: Some(model),
        }
    }

    /// The model this target stages work for, if any.
    #[must_use]
    pub const fn model(&self) -> Option<&ActiveEmbedding> {
        self.active.as_ref()
    }

    /// Stage the memory's embedding work, or the guard that no model is
    /// active, into the caller's transaction.
    ///
    /// # Errors
    ///
    /// Rahi validation errors for an invalid scope or memory identity.
    pub fn stage(
        &self,
        txn: &mut TxnBuilder,
        scope_id: &str,
        memory_id: MemoryId,
        now: UnixSeconds,
    ) -> Result<(), Error> {
        match &self.active {
            Some(model) => stage_active_embedding(txn, scope_id, memory_id, model, now),
            None => {
                // Abort the whole write if a model became active after the
                // observation. The SELECT copies the active row, so it emits
                // a row only then, and that row's revision is already the
                // table's primary key: the insert cannot succeed whatever
                // the other columns allow.
                txn.push(Statement::new(
                    "INSERT INTO embedding_model
                         (model_id, revision, dims, normalized, first_seen, active)
                     SELECT model_id, revision, dims, normalized, first_seen, active
                     FROM embedding_model WHERE active = 1",
                ));
                Ok(())
            }
        }
    }
}

/// Stage embedding work for the model observed active by the caller.
///
/// The caller reads the active model through the leader before building its
/// transaction. The guard statement makes an activation change before commit
/// abort the complete capture instead of staging work under a stale model
/// identity.
///
/// # Errors
///
/// Rahi validation errors for an invalid scope or memory identity.
pub fn stage_active_embedding(
    txn: &mut TxnBuilder,
    scope_id: &str,
    memory_id: MemoryId,
    model: &ActiveEmbedding,
    now: UnixSeconds,
) -> Result<(), Error> {
    let receipt = ReceiptKey::new(scope_id, EMBEDDING_NAMESPACE, memory_id.to_string())?;
    let key = ProcessingKey::new(
        receipt,
        model.revision,
        embedding_processor(model.revision),
        &model.model_id,
    )?;
    // Abort the whole capture if activation changed after the leader read.
    // The SELECT emits no row when the identity is still active. Otherwise
    // it attempts an impossible NULL model id, including when the revision
    // row is absent, so SQLite rolls the complete transaction back.
    txn.push(Statement::with_params(
        "INSERT INTO embedding_model
             (model_id, revision, dims, normalized, first_seen, active)
         SELECT NULL, ?1, 0, 0, 0, 0
         WHERE NOT EXISTS (
             SELECT 1 FROM embedding_model
             WHERE revision = ?1 AND model_id = ?2 AND active = 1
         )",
        vec![
            Value::Integer(i64::from(model.revision)),
            Value::from(model.model_id.as_str()),
        ],
    ));
    Work::stage_work(txn, &key, now);
    Ok(())
}

/// Read one worker input through the leader.
///
/// # Errors
///
/// Store errors or an invalid stored record.
pub async fn embedding_memory(
    store: &StoreHandle,
    scope_id: &str,
    memory_id: MemoryId,
) -> Result<Option<EmbeddingMemory>, Error> {
    let rows: Vec<MemoryRow> = store
        .query_consistent(
            "SELECT record, status FROM memory WHERE scope_id = ?1 AND id = ?2",
            vec![Value::from(scope_id), Value::from(memory_id.to_string())],
        )
        .await?;
    rows.into_iter()
        .next()
        .map(|row| {
            let memory = if matches!(row.status.as_str(), "erased" | "quarantined") {
                None
            } else {
                Some(serde_json::from_str(&row.record).map_err(|error| {
                    Error::Integrity(format!(
                        "memory {memory_id} cannot be decoded for embedding: {error}"
                    ))
                })?)
            };
            Ok(EmbeddingMemory {
                memory,
                status: row.status,
            })
        })
        .transpose()
}

/// Abort a caller's transaction unless the scoped memory remains live.
pub fn stage_live_memory_guard(txn: &mut TxnBuilder, scope_id: &str, memory_id: MemoryId) {
    txn.push(Statement::with_params(
        "INSERT INTO chunk (chunk_id)
         SELECT NULL
         WHERE NOT EXISTS (
             SELECT 1 FROM memory
             WHERE scope_id = ?1 AND id = ?2
               AND status NOT IN ('erased', 'quarantined')
         )",
        vec![Value::from(scope_id), Value::from(memory_id.to_string())],
    ));
}

/// Abort a caller's transaction unless the scoped memory is still quarantined.
pub fn stage_quarantined_memory_guard(txn: &mut TxnBuilder, scope_id: &str, memory_id: MemoryId) {
    txn.push(Statement::with_params(
        "INSERT INTO chunk (chunk_id)
         SELECT NULL
         WHERE NOT EXISTS (
             SELECT 1 FROM memory
             WHERE scope_id = ?1 AND id = ?2 AND status = 'quarantined'
         )",
        vec![Value::from(scope_id), Value::from(memory_id.to_string())],
    ));
}

/// Select a bounded page of live memories lacking one model revision.
///
/// # Errors
///
/// Store errors or an invalid stored memory identifier.
pub async fn memories_missing_embedding(
    store: &StoreHandle,
    scope_id: &str,
    revision: u32,
    after: &str,
    limit: i64,
) -> Result<Vec<MemoryId>, Error> {
    let rows: Vec<IdRow> = store
        .query_consistent(
            "SELECT memory.id AS id FROM memory
             WHERE memory.scope_id = ?1
               AND memory.status NOT IN ('erased', 'quarantined')
               AND memory.id > ?2
               AND NOT EXISTS (
                 SELECT 1 FROM embedding
                 WHERE embedding.scope_id = ?1
                   AND embedding.memory_id = memory.id
                   AND embedding.model_revision = ?3
               )
             ORDER BY memory.id LIMIT ?4",
            vec![
                Value::from(scope_id),
                Value::from(after),
                Value::Integer(i64::from(revision)),
                Value::Integer(limit),
            ],
        )
        .await?;
    rows.into_iter()
        .map(|row| {
            row.id
                .parse::<MemoryId>()
                .map_err(|error| Error::Integrity(format!("stored memory id is invalid: {error}")))
        })
        .collect()
}

/// One live memory as a re-embedding preview sees it (spec 049 B-2).
#[derive(Clone, Debug, PartialEq)]
pub struct ReembeddingCandidate {
    /// The memory.
    pub memory_id: MemoryId,
    /// Chunks holding a vector under the revision asked about.
    pub embedded_chunks: u64,
    /// The record, only when the memory has no vector under that revision:
    /// a pass selects exactly these ([`memories_missing_embedding`]).
    pub unembedded: Option<Memory>,
}

#[derive(Debug, Deserialize)]
struct ReembeddingRow {
    id: String,
    embedded_chunks: i64,
    record: Option<String>,
}

/// Read a bounded page of a scope's live memories with their embedding state
/// under one model revision, in id order after `after`.
///
/// One statement answers both questions, so a memory is never counted as
/// embedded and as missing at once. An empty page ends the walk.
///
/// # Errors
///
/// Store errors or a corrupt stored record, identifier, or count.
pub async fn reembedding_page(
    store: &impl ReadStore,
    scope_id: &str,
    revision: u32,
    after: Option<MemoryId>,
    limit: u32,
) -> Result<Vec<ReembeddingCandidate>, Error> {
    let rows: Vec<ReembeddingRow> = store
        .query_consistent(
            "SELECT id, embedded_chunks,
                    CASE WHEN embedded_chunks = 0 THEN record END AS record
             FROM (
               SELECT memory.id AS id, memory.record AS record,
                      (SELECT COUNT(*) FROM embedding
                       WHERE embedding.scope_id = ?1
                         AND embedding.memory_id = memory.id
                         AND embedding.model_revision = ?3) AS embedded_chunks
               FROM memory
               WHERE memory.scope_id = ?1
                 AND memory.status NOT IN ('erased', 'quarantined')
                 AND memory.id > ?2
               ORDER BY memory.id LIMIT ?4
             ) ORDER BY id",
            vec![
                Value::from(scope_id),
                Value::from(after.map_or_else(String::new, |id| id.to_string())),
                Value::Integer(i64::from(revision)),
                Value::Integer(i64::from(limit)),
            ],
        )
        .await?;
    rows.into_iter()
        .map(|row| {
            let memory_id = row.id.parse::<MemoryId>().map_err(|error| {
                Error::Integrity(format!("stored memory id is invalid: {error}"))
            })?;
            Ok(ReembeddingCandidate {
                memory_id,
                embedded_chunks: u64::try_from(row.embedded_chunks)
                    .map_err(|_| Error::Integrity("embedded chunk count is negative".to_owned()))?,
                unembedded: row
                    .record
                    .map(|record| {
                        serde_json::from_str(&record).map_err(|error| {
                            Error::Integrity(format!(
                                "memory {memory_id} cannot be decoded for embedding: {error}"
                            ))
                        })
                    })
                    .transpose()?,
            })
        })
        .collect()
}

/// Count live memories from the maintained scope counters.
///
/// # Errors
///
/// Store errors, a missing aggregate row, or a negative counter.
pub async fn live_memory_total(store: &impl ReadStore, scope_id: &str) -> Result<u64, Error> {
    let rows: Vec<CountRow> = store
        .query(
            "SELECT COALESCE(SUM(count), 0) AS count FROM scope_counter
             WHERE scope_id = ?1 AND status NOT IN ('erased', 'quarantined')",
            vec![Value::from(scope_id)],
        )
        .await?;
    let count = rows
        .first()
        .ok_or_else(|| Error::Integrity("live memory count returned no row".to_owned()))?
        .count;
    u64::try_from(count).map_err(|_| Error::Integrity("live memory count is negative".to_owned()))
}

/// Count live memories with embeddings, grouped by model revision.
///
/// # Errors
///
/// Store errors or corrupt revision and count values.
pub async fn embedding_coverage(
    store: &impl ReadStore,
    scope_id: &str,
) -> Result<Vec<(u32, u64)>, Error> {
    let rows: Vec<CoverageRow> = store
        .query(
            "SELECT embedding.model_revision AS revision,
                    COUNT(DISTINCT memory.id) AS embedded
             FROM embedding
             JOIN memory ON memory.scope_id = embedding.scope_id
                        AND memory.id = embedding.memory_id
                        AND memory.status NOT IN ('erased', 'quarantined')
             WHERE embedding.scope_id = ?1
             GROUP BY embedding.model_revision",
            vec![Value::from(scope_id)],
        )
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok((
                u32::try_from(row.revision)
                    .map_err(|_| Error::Integrity("coverage revision is outside u32".to_owned()))?,
                u64::try_from(row.embedded)
                    .map_err(|_| Error::Integrity("embedded coverage is negative".to_owned()))?,
            ))
        })
        .collect()
}

/// Abort a revision-drop transaction unless active coverage is complete.
pub fn stage_complete_embedding_coverage_guard(txn: &mut TxnBuilder, scope_id: &str) {
    txn.push(Statement::with_params(
        "INSERT INTO chunk (chunk_id)
         SELECT NULL
         WHERE EXISTS (
           SELECT 1 FROM memory
           WHERE memory.scope_id = ?1
             AND memory.status NOT IN ('erased', 'quarantined')
             AND NOT EXISTS (
               SELECT 1 FROM embedding
               WHERE embedding.scope_id = ?1
                 AND embedding.memory_id = memory.id
                 AND embedding.model_revision = (
                   SELECT revision FROM embedding_model WHERE active = 1
                 )
             )
         )",
        vec![Value::from(scope_id)],
    ));
}

/// Read one scope's embedding queue aggregates through the leader.
///
/// The result contains no memory records or identifiers. The join exists only
/// to distinguish work still held by quarantine from an admitted dead letter.
/// A dead embedding row of a replaced revision is not counted once its memory
/// has a vector under the active one (spec 015 D-39). The extraction queue,
/// which shares this statement, has no such exemption.
///
/// # Errors
///
/// Store errors or a missing aggregate row.
pub async fn embedding_queue_counts(
    store: &impl ReadStore,
    scope_id: &str,
    namespace: &str,
    processor_glob: &str,
    revision_offset: i64,
) -> Result<EmbeddingQueueCounts, Error> {
    let rows: Vec<QueueRow> = store
        .query_consistent(
            "SELECT
               COALESCE(SUM(CASE
                 WHEN processing.state IN ('pending', 'claimed', 'failed')
                  AND NOT processing.held THEN 1
                 ELSE 0
               END), 0) AS pending,
               COALESCE(SUM(processing.held), 0) AS held,
               COALESCE(SUM(CASE
                 WHEN processing.state = 'dead'
                  AND NOT (
                    COALESCE(attempt.error_class, '') = 'quarantined'
                    AND COALESCE(memory.status, '') = 'quarantined'
                  ) THEN 1
                 ELSE 0
               END), 0) AS dead,
               COALESCE(SUM(CASE
                 WHEN processing.state = 'dead'
                  AND attempt.error_class = 'quarantined'
                  AND memory.status = 'quarantined' THEN 1
                 ELSE 0
               END), 0) AS quarantined,
               MIN(CASE
                 WHEN processing.state IN ('pending', 'claimed', 'failed')
                  AND NOT processing.held
                 THEN processing.created_at
               END) AS oldest_pending_created_at
             FROM (
               SELECT queued.*, queued.state = 'failed' AND EXISTS (
                 SELECT 1 FROM rahi_processing_attempt AS last
                 WHERE last.key_digest = queued.key_digest
                   AND last.revision = queued.revision
                   AND last.processor = queued.processor
                   AND last.processor_revision = queued.processor_revision
                   AND last.attempt = queued.attempt
                   AND last.error_class IN ('cap_reached', 'not_authorized')
               ) AS held
               FROM rahi_processing AS queued
               WHERE queued.tenant = ?1 AND queued.namespace = ?2
             ) AS processing
             LEFT JOIN rahi_processing_attempt AS attempt
               ON attempt.key_digest = processing.key_digest
              AND attempt.revision = processing.revision
              AND attempt.processor = processing.processor
              AND attempt.processor_revision = processing.processor_revision
              AND attempt.attempt = processing.attempt
              AND attempt.outcome = 'dead'
             LEFT JOIN memory
               ON memory.scope_id = ?1
              AND memory.scope_id = processing.tenant
              AND memory.id = processing.key
             WHERE processing.state IN ('pending', 'claimed', 'failed', 'dead')
               AND NOT (
                 processing.state = 'dead'
                 AND processing.processor GLOB 'embed.r*'
                 AND EXISTS (
                   SELECT 1 FROM embedding
                   JOIN embedding_model
                     ON embedding_model.revision = embedding.model_revision
                    AND embedding_model.active = 1
                   WHERE embedding.scope_id = ?1
                     AND embedding.memory_id = processing.key
                     AND embedding.model_revision <> processing.revision
                 )
               )
               AND processing.tenant = ?1
               AND processing.namespace = ?2
               AND processing.processor GLOB ?3
               AND substr(processing.processor, ?4) NOT GLOB '*[^0-9]*'",
            vec![
                Value::from(scope_id),
                Value::from(namespace),
                Value::from(processor_glob),
                Value::Integer(revision_offset),
            ],
        )
        .await?;
    let row = rows
        .first()
        .ok_or_else(|| Error::Integrity("embedding queue count returned no row".to_owned()))?;
    Ok(EmbeddingQueueCounts {
        pending: row.pending,
        held: row.held,
        dead: row.dead,
        quarantined: row.quarantined,
        oldest_pending_created_at: row.oldest_pending_created_at,
    })
}

//! Durable embedding work over Rahi's fenced processing queue.

use std::mem::size_of;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aicortex_index::text::ChunkText;
use aicortex_index::tokenize::TokenizerConfig;
use aicortex_store::text_postings;
use aicortex_store::{
    Admission, BatchDebit, CAP_REACHED, EmbeddingSpendRepo, MAX_SPEND_MICROS, NOT_AUTHORIZED,
    ReadStore, attempts_given_up, embedding_memory, embedding_queue_counts, is_pass_work,
    memories_missing_embedding, stage_live_memory_guard, stage_pass_marker,
    stage_pass_marker_removal, stage_quarantined_memory_guard,
};
use aicortex_types::{Memory, MemoryId, Status};
use rahi_store::{
    Claim, FailureDetail, ProcessingKey, ReceiptKey, RetryPolicy, Statement, StoreHandle,
    TxnBuilder, Value, Work,
};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

pub use aicortex_store::{
    ActiveEmbedding, EMBEDDING_NAMESPACE, EMBEDDING_PROCESSOR, embedding_processor,
    stage_active_embedding,
};

use crate::chunk::{Chunk, Chunker};
use crate::provider::{EmbeddingProvider, validate_batch};
use crate::registry::{Coverage, ModelRegistry, ModelRevision, seconds_to_sql};
use crate::spend::{Billing, HOLD};

/// Maximum number of memories one re-embedding scheduler pass may stage.
pub const MAX_REEMBED_BATCH: u32 = 500;

/// Maximum raw vector bytes submitted by one derivative transaction.
const MAX_DERIVATIVE_VECTOR_BYTES: usize = 1024 * 1024;

/// Bounds for one worker drain.
#[derive(Clone, Copy, Debug)]
pub struct WorkerConfig {
    /// Maximum jobs claimed in one drain.
    pub batch_size: u32,
    /// How long one claim remains valid.
    pub hold_for: Duration,
    /// Exponential retry and dead-letter policy.
    pub retry: RetryPolicy,
}

impl WorkerConfig {
    /// Validate operational bounds.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for a zero batch, hold time, attempts, or backoff.
    pub fn validate(self) -> Result<Self, Error> {
        if self.batch_size == 0
            || self.hold_for < Duration::from_secs(2)
            || self.retry.max_attempts == 0
            || self.retry.base.is_zero()
            || self.retry.cap.is_zero()
        {
            return Err(Error::Config(
                "embedding worker bounds must be non-zero and hold_for must be at least two seconds"
                    .to_owned(),
            ));
        }
        Ok(self)
    }
}

/// What one drain observed and committed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerReport {
    /// Claims reserved from the durable queue.
    pub claimed: u64,
    /// Claims whose vectors and completion committed together.
    pub completed: u64,
    /// Claims moved to a later retry.
    pub failed: u64,
    /// Claims moved to the dead letter.
    pub dead: u64,
    /// Claims retained as quarantined work for later governed admission.
    pub quarantined: u64,
    /// Claims of a re-embedding pass put back to wait, because nothing may be
    /// spent on them now (049 B-5). They are not failures.
    pub held: u64,
}

/// Queue state surfaced by preflight and metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueHealth {
    /// Pending, claimed, or retrying jobs. Held ones are not among them.
    pub pending: u64,
    /// Jobs of a re-embedding pass that wait at its cost cap (049 B-5).
    pub held: u64,
    /// Failed jobs that exhausted the configured attempt ceiling.
    pub dead: u64,
    /// Quarantined jobs retained for later governed admission.
    pub quarantined: u64,
    /// Age in seconds of the oldest unfinished job that is not held.
    pub oldest_pending_age_seconds: Option<u64>,
}

/// Embedding state used by preflight and operator metrics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingPreflight {
    /// Revision serving queries now, if one has been activated.
    pub active: Option<ModelRevision>,
    /// Durable work state across every embedding revision in this scope.
    pub queue: QueueHealth,
    /// Live-memory coverage for each known revision in this scope.
    pub coverage: Vec<Coverage>,
    /// Live memories in this scope, including when no model is registered.
    pub live_memories: u64,
}

/// Scope-wide embedding state without coverage details.
#[derive(Clone, Copy, Debug)]
pub struct EmbeddingScope<'a>(&'a EmbeddingPreflight);

impl EmbeddingPreflight {
    /// Read the current preflight observations for `scope_id`.
    ///
    /// The active model, queue, and coverage are separate store observations,
    /// not an atomic snapshot.
    ///
    /// # Errors
    ///
    /// Store errors or corrupt persisted values.
    pub async fn read(
        store: &impl ReadStore,
        scope_id: &str,
        now: UnixSeconds,
    ) -> Result<Self, Error> {
        Ok(Self {
            active: ModelRegistry::active(store).await?,
            queue: queue_health(store, scope_id, now).await?,
            coverage: ModelRegistry::coverage(store, scope_id).await?,
            live_memories: ModelRegistry::live_total(store, scope_id).await?,
        })
    }

    /// Warning text when dead embedding work makes readiness degraded.
    #[must_use]
    pub fn readiness_warning(&self) -> Option<&'static str> {
        if self.queue.dead > 0 {
            Some("dead embedding work requires operator attention")
        } else if self.live_memories > 0 && self.active.is_none() {
            Some("live memories have no active embedding model")
        } else if let Some(active) = &self.active
            && self
                .coverage
                .iter()
                .find(|coverage| coverage.revision == active.revision)
                .is_none_or(|coverage| coverage.embedded < self.live_memories)
        {
            Some("active embedding coverage is incomplete")
        } else {
            None
        }
    }

    /// Format scope-wide state separately from coverage details.
    #[must_use]
    pub const fn scope_summary(&self) -> EmbeddingScope<'_> {
        EmbeddingScope(self)
    }
}

impl std::fmt::Display for EmbeddingScope<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let active = self.0.active.as_ref().map_or_else(
            || "none".to_owned(),
            |model| format!("{}@{}", model.model_id.as_str(), model.revision),
        );
        let oldest = self.0.queue.oldest_pending_age_seconds.map_or_else(
            || {
                if self.0.queue.pending == 0 {
                    "none".to_owned()
                } else {
                    "unknown".to_owned()
                }
            },
            |age| age.to_string(),
        );
        write!(
            formatter,
            "active={active} pending={} dead={} quarantined={} held={} oldest_pending_seconds={oldest}",
            self.0.queue.pending, self.0.queue.dead, self.0.queue.quarantined, self.0.queue.held
        )?;
        if let Some(warning) = self.0.readiness_warning() {
            write!(formatter, " warning={warning}")?;
        }
        Ok(())
    }
}

impl std::fmt::Display for EmbeddingPreflight {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let coverage = self
            .coverage
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        write!(
            formatter,
            "{} live={} coverage=[{coverage}]",
            self.scope_summary(),
            self.live_memories
        )
    }
}

/// Progress from one bounded re-embedding scheduler pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReembeddingBatch {
    /// Work identities staged in this pass.
    pub staged: u32,
    /// Last memory considered, for the next pass.
    pub cursor: Option<MemoryId>,
    /// Whether at least one further eligible memory was observed.
    pub more: bool,
}

/// What became of one claimed item (spec 020 B-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressKind {
    /// The vectors and the completion committed together.
    Embedded,
    /// The provider failed and the item is scheduled for a retry.
    Retrying,
    /// The item exhausted its attempts and moved to the dead letter.
    DeadLettered,
}

impl ProgressKind {
    /// The state label an event carries.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Embedded => "embedded",
            Self::Retrying => "retrying",
            Self::DeadLettered => "dead_lettered",
        }
    }
}

/// One item's progress: ids and a state, never a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkProgress {
    /// The scope the memory belongs to, by its stored id.
    pub scope_id: String,
    /// The memory.
    pub memory_id: String,
    /// The model revision the work was for.
    pub revision: u32,
    /// What happened.
    pub kind: ProgressKind,
}

/// A callback a worker calls after each item (spec 020 B-6). It must not
/// block: a caller that needs I/O hands the value to a task.
#[derive(Clone)]
pub struct ProgressObserver(Arc<dyn Fn(WorkProgress) + Send + Sync>);

impl ProgressObserver {
    /// Wrap `observer`.
    pub fn new(observer: impl Fn(WorkProgress) + Send + Sync + 'static) -> Self {
        Self(Arc::new(observer))
    }
}

impl std::fmt::Debug for ProgressObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProgressObserver")
    }
}

/// A worker bound to one active model revision.
#[derive(Clone, Debug)]
pub struct EmbeddingWorker<P> {
    provider: P,
    model: ModelRevision,
    chunker: Chunker,
    config: WorkerConfig,
    holder: String,
    processor: String,
    observer: Option<ProgressObserver>,
}

#[derive(Debug, Deserialize)]
struct AttemptCountRow {
    count: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProcessOutcome {
    Completed,
    Deferred,
    Quarantined(Claim),
    Held,
}

/// Whether a batch may be sent.
enum Entry {
    /// It costs nothing, or is not work of a pass.
    Free,
    /// Its ceiling is debited.
    Debited(BatchDebit),
    /// Nothing may be spent on it now, for this reason.
    Closed(&'static str),
}

#[derive(Debug)]
enum ProcessError {
    // The claim is boxed so the error stays small beside the outcome.
    Item { error: Error, claim: Box<Claim> },
    Infrastructure(Error),
}

impl ProcessError {
    fn item(error: Error, claim: &Claim) -> Self {
        Self::Item {
            error,
            claim: Box::new(claim.clone()),
        }
    }
}

impl<P: EmbeddingProvider> EmbeddingWorker<P> {
    /// Bind one process to the provider resolved at boot.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when the worker bounds, holder, or model/provider
    /// identity disagree.
    pub fn new(
        provider: P,
        model: ModelRevision,
        chunker: Chunker,
        config: WorkerConfig,
        holder: impl Into<String>,
    ) -> Result<Self, Error> {
        let config = config.validate()?;
        let holder = holder.into();
        if holder.is_empty() {
            return Err(Error::Config(
                "embedding worker holder must not be empty".to_owned(),
            ));
        }
        if provider.id() != model.model_id
            || provider.dims() != model.dims
            || provider.normalized() != model.normalized
        {
            return Err(Error::Config(
                "embedding provider does not match the active model revision".to_owned(),
            ));
        }
        let processor = embedding_processor(model.revision);
        Ok(Self {
            provider,
            model,
            chunker,
            config,
            holder,
            processor,
            observer: None,
        })
    }

    /// Report each item's outcome to `observer` (spec 020 B-6).
    #[must_use]
    pub fn with_observer(mut self, observer: ProgressObserver) -> Self {
        self.observer = Some(observer);
        self
    }

    fn notify(&self, claim: &Claim, kind: ProgressKind) {
        if let Some(observer) = &self.observer {
            (observer.0)(WorkProgress {
                scope_id: claim.key.receipt.tenant.as_str().to_owned(),
                memory_id: claim.key.receipt.key.clone(),
                revision: claim.key.revision,
                kind,
            });
        }
    }

    /// Drain one bounded batch.
    ///
    /// Each successful item writes all chunks and vectors in the same
    /// transaction as the fenced work completion. A failure records a
    /// bounded error and either retries or dead-letters under the same claim.
    ///
    /// # Errors
    ///
    /// Store errors while claiming or committing work.
    pub async fn drain(
        &self,
        store: &StoreHandle,
        now: UnixSeconds,
    ) -> Result<WorkerReport, Error> {
        let lease = store
            .lease(&format!("aicortex.embed.worker/{}", self.model.revision))
            .await?;
        let result = async {
            // Rahi's namespace sweep closes expired attempts. Its terminal
            // ceiling is deliberately disabled here because the chassis sees
            // raw attempts, while this pipeline excludes administrative
            // deactivation and quarantine attempts from provider retry
            // budgets. The row-specific effective ceiling is enforced below
            // immediately after reclaim and before a provider call.
            let expiry_sweep_policy = RetryPolicy {
                max_attempts: u32::MAX,
                ..self.config.retry
            };
            let swept = Work::sweep(
                store,
                EMBEDDING_NAMESPACE,
                &expiry_sweep_policy,
                now,
                self.config.batch_size,
            )
            .await?;
            let mut report = WorkerReport {
                dead: swept.dead,
                ..WorkerReport::default()
            };
            let Some(active) = ModelRegistry::active(store).await? else {
                return Ok(report);
            };
            if active.revision == self.model.revision && !same_model_revision(&active, &self.model)
            {
                return Ok(report);
            }
            let started = Instant::now();
            for _ in 0..self.config.batch_size {
                let item_now = elapsed_now(now, started);
                let mut claims = Work::next(
                    store,
                    EMBEDDING_NAMESPACE,
                    &self.processor,
                    &self.holder,
                    self.config.hold_for,
                    item_now,
                    1,
                )
                .await?;
                let Some(claim) = claims.pop() else {
                    break;
                };
                report.claimed = report.claimed.saturating_add(1);
                let effective_retry = self.provider_retry_policy(store, &claim).await?;
                // Held work never becomes dead, also when its claims expired
                // more often than the budget allows, so this comes first.
                if claim.attempt > effective_retry.max_attempts
                    && self.closed_to(store, &claim).await?.is_none()
                {
                    match self
                        .record_expired_budget(store, &claim, elapsed_now(now, started))
                        .await
                    {
                        Ok(()) => {}
                        Err(Error::Conflict(_)) => continue,
                        Err(error) => return Err(error),
                    }
                    report.dead = report.dead.saturating_add(1);
                    self.notify(&claim, ProgressKind::DeadLettered);
                    break;
                }
                match self.process(store, &claim, now, started).await {
                    Ok(ProcessOutcome::Completed) => {
                        report.completed = report.completed.saturating_add(1);
                    }
                    Ok(ProcessOutcome::Held) => {
                        report.held = report.held.saturating_add(1);
                    }
                    Ok(ProcessOutcome::Deferred) => break,
                    Ok(ProcessOutcome::Quarantined(quarantined_claim)) => {
                        match self
                            .record_quarantine(store, &quarantined_claim, elapsed_now(now, started))
                            .await
                        {
                            Ok(true) => {
                                report.quarantined = report.quarantined.saturating_add(1);
                            }
                            // Admitted meanwhile: the job is pending again.
                            Ok(false) | Err(Error::Conflict(_)) => continue,
                            Err(error) => return Err(error),
                        }
                    }
                    Err(ProcessError::Item { error, claim }) => {
                        let dead = match self
                            .record_failure(store, &claim, &error, elapsed_now(now, started))
                            .await
                        {
                            Ok(dead) => dead,
                            Err(Error::Conflict(_)) => continue,
                            Err(error) => return Err(error),
                        };
                        if dead {
                            report.dead = report.dead.saturating_add(1);
                            self.notify(&claim, ProgressKind::DeadLettered);
                        } else {
                            report.failed = report.failed.saturating_add(1);
                            self.notify(&claim, ProgressKind::Retrying);
                        }
                        break;
                    }
                    Err(ProcessError::Infrastructure(Error::Conflict(_))) => continue,
                    Err(ProcessError::Infrastructure(error)) => return Err(error),
                }
            }
            Ok(report)
        }
        .await;
        lease.release().await;
        result
    }

    async fn process(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        origin: UnixSeconds,
        started: Instant,
    ) -> Result<ProcessOutcome, ProcessError> {
        let now = elapsed_now(origin, started);
        if claim.key.processor != embedding_processor(claim.key.revision) {
            return Err(ProcessError::item(
                Error::Conflict(format!(
                    "embedding work processor {} does not match revision {}",
                    claim.key.processor, claim.key.revision,
                )),
                claim,
            ));
        }
        match ModelRegistry::active(store)
            .await
            .map_err(ProcessError::Infrastructure)?
        {
            Some(active)
                if claim.key.revision == self.model.revision
                    && claim.key.processor_revision == self.model.model_id.as_str()
                    && same_model_revision(&active, &self.model) => {}
            Some(_) => {
                self.complete_empty(store, claim, now).await?;
                return Ok(ProcessOutcome::Completed);
            }
            None => {
                // The pre-claim check handles the steady state. If deactivation
                // races a held claim, immediately return the same durable key to
                // pending. Completing it would prevent a later activation of
                // this revision from ever embedding the memory.
                self.defer_inactive_model(store, claim, now).await?;
                return Ok(ProcessOutcome::Deferred);
            }
        }
        let memory_id = claim.key.receipt.key.parse::<MemoryId>().map_err(|error| {
            ProcessError::item(
                Error::Integrity(format!("embedding work memory id is invalid: {error}")),
                claim,
            )
        })?;
        let Some(row) = embedding_memory(store, claim.key.receipt.tenant.as_str(), memory_id)
            .await
            .map_err(ProcessError::Infrastructure)?
        else {
            self.complete_empty(store, claim, now).await?;
            return Ok(ProcessOutcome::Completed);
        };
        if row.status == Status::Erased.label() {
            self.complete_empty(store, claim, now).await?;
            return Ok(ProcessOutcome::Completed);
        }
        if row.status == Status::Quarantined.label() {
            return Ok(ProcessOutcome::Quarantined(claim.clone()));
        }
        let memory = row.memory.ok_or_else(|| {
            ProcessError::item(
                Error::Integrity(format!(
                    "live memory {} has no decodable record",
                    claim.key.receipt.key
                )),
                claim,
            )
        })?;
        let chunks = embeddable_chunks(&self.chunker, self.model.dims, &memory)
            .map_err(|error| ProcessError::item(error, claim))?;
        let text = chunks
            .iter()
            .map(|chunk| chunk.text.as_str())
            .collect::<Vec<_>>();
        let claim = Work::renew(
            store,
            claim,
            self.config.hold_for,
            elapsed_now(origin, started),
        )
        .await
        .map_err(ProcessError::Infrastructure)?;
        let debit = match self
            .admit(
                store,
                &claim,
                memory_id,
                &text,
                elapsed_now(origin, started),
            )
            .await?
        {
            Entry::Free => None,
            Entry::Debited(debit) => Some(debit),
            Entry::Closed(class) => {
                self.hold(store, &claim, class, elapsed_now(origin, started))
                    .await?;
                return Ok(ProcessOutcome::Held);
            }
        };
        let answer =
            tokio::time::timeout(self.config.hold_for / 2, self.provider.embed_billed(&text)).await;
        // A call that failed or gave no usage may have been billed, and keeps
        // its ceiling (049 B-5).
        if let Some(debit) = debit {
            let billed = match &answer {
                Ok(Ok(embedded)) => embedded.billed_tokens,
                _ => None,
            };
            self.settle(store, &debit, billed, elapsed_now(origin, started))
                .await?;
        }
        let vectors = answer
            .map_err(|_| {
                ProcessError::item(
                    Error::Upstream(format!(
                        "embedding provider exceeded its {:?} processing deadline",
                        self.config.hold_for / 2
                    )),
                    &claim,
                )
            })?
            .map_err(|error| ProcessError::item(error, &claim))?
            .vectors;
        validate_batch(&self.provider, chunks.len(), &vectors)
            .map_err(|error| ProcessError::item(error, &claim))?;
        let now = elapsed_now(origin, started);

        let mut txn = TxnBuilder::new();
        stage_derivative_commit_guards(
            &mut txn,
            claim.key.receipt.tenant.as_str(),
            memory.id,
            &self.model,
        );
        txn.push(Statement::with_params(
            "DELETE FROM embedding
             WHERE scope_id = ?1 AND memory_id = ?2 AND model_revision = ?3",
            vec![
                Value::from(claim.key.receipt.tenant.as_str()),
                Value::from(memory.id.to_string()),
                Value::Integer(i64::from(self.model.revision)),
            ],
        ));
        // Spec 016 B-5: the chunk's text postings are replaced with the chunk,
        // in this transaction, so the text index never describes chunks that
        // are gone or misses chunks that exist.
        text_postings::stage_uncount_memory(
            &mut txn,
            claim.key.receipt.tenant.as_str(),
            &memory.id.to_string(),
            Some(self.model.revision),
        );
        text_postings::stage_delete_memory_postings(
            &mut txn,
            claim.key.receipt.tenant.as_str(),
            &memory.id.to_string(),
            Some(self.model.revision),
        );
        txn.push(Statement::with_params(
            "DELETE FROM chunk
             WHERE scope_id = ?1 AND memory_id = ?2 AND model_revision = ?3",
            vec![
                Value::from(claim.key.receipt.tenant.as_str()),
                Value::from(memory.id.to_string()),
                Value::Integer(i64::from(self.model.revision)),
            ],
        ));
        for (chunk, vector) in chunks.iter().zip(vectors.iter()) {
            let id = chunk_id(
                claim.key.receipt.tenant.as_str(),
                memory.id,
                self.model.revision,
                chunk.ordinal,
            );
            aicortex_index::text::stage_chunk(
                &mut txn,
                &ChunkText {
                    scope_id: claim.key.receipt.tenant.as_str(),
                    memory_id: memory.id,
                    revision: self.model.revision,
                    chunk_id: &id,
                    text: &chunk.text,
                },
                &TokenizerConfig::default(),
            );
            txn.push(Statement::with_params(
                "INSERT INTO chunk
                 (chunk_id, scope_id, memory_id, model_revision, ordinal, byte_start, byte_end)
                 VALUES (?7, ?1, ?2, ?3, ?4, ?5, ?6)",
                vec![
                    Value::from(claim.key.receipt.tenant.as_str()),
                    Value::from(memory.id.to_string()),
                    Value::Integer(i64::from(self.model.revision)),
                    Value::Integer(i64::from(chunk.ordinal)),
                    Value::Integer(
                        usize_to_sql(chunk.byte_start)
                            .map_err(|error| ProcessError::item(error, &claim))?,
                    ),
                    Value::Integer(
                        usize_to_sql(chunk.byte_end)
                            .map_err(|error| ProcessError::item(error, &claim))?,
                    ),
                    Value::from(id),
                ],
            ));
            txn.push(Statement::with_params(
                "INSERT INTO embedding
                 (scope_id, memory_id, model_id, model_revision, chunk_ordinal, dims,
                  normalized, vector, updated)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                vec![
                    Value::from(claim.key.receipt.tenant.as_str()),
                    Value::from(memory.id.to_string()),
                    Value::from(self.model.model_id.as_str()),
                    Value::Integer(i64::from(self.model.revision)),
                    Value::Integer(i64::from(chunk.ordinal)),
                    Value::Integer(i64::from(vector.dims())),
                    Value::from(self.model.normalized),
                    Value::from(vector.to_le_bytes()),
                    Value::Integer(seconds_to_sql(now)),
                ],
            ));
        }
        Work::complete(&mut txn, &claim, now);
        stage_unmark(&mut txn, &claim);
        match store.txn(txn.into_statements()).await {
            Ok(_) => {
                self.notify(&claim, ProgressKind::Embedded);
                Ok(ProcessOutcome::Completed)
            }
            Err(error) => {
                self.reconcile_commit_failure(store, &claim, error, now)
                    .await
            }
        }
    }

    async fn reconcile_commit_failure(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        error: Error,
        now: UnixSeconds,
    ) -> Result<ProcessOutcome, ProcessError> {
        let memory_id = claim.key.receipt.key.parse::<MemoryId>().map_err(|error| {
            ProcessError::item(
                Error::Integrity(format!("embedding work memory id is invalid: {error}")),
                claim,
            )
        })?;
        let row = embedding_memory(store, claim.key.receipt.tenant.as_str(), memory_id)
            .await
            .map_err(ProcessError::Infrastructure)?;
        match row.as_ref().map(|row| row.status.as_str()) {
            Some(status) if status == Status::Quarantined.label() => {
                return Ok(ProcessOutcome::Quarantined(claim.clone()));
            }
            None => {
                self.complete_empty(store, claim, now).await?;
                return Ok(ProcessOutcome::Completed);
            }
            Some(status) if status == Status::Erased.label() => {
                self.complete_empty(store, claim, now).await?;
                return Ok(ProcessOutcome::Completed);
            }
            Some(_) => {}
        }
        let active = ModelRegistry::active(store)
            .await
            .map_err(ProcessError::Infrastructure)?;
        match active.as_ref() {
            None => {
                self.defer_inactive_model(store, claim, now).await?;
                return Ok(ProcessOutcome::Deferred);
            }
            Some(model) if !same_model_revision(model, &self.model) => {
                self.complete_empty(store, claim, now).await?;
                return Ok(ProcessOutcome::Completed);
            }
            Some(_) => {}
        }
        Err(ProcessError::item(error, claim))
    }

    /// Why nothing may be spent on this claim now, if it is work of a pass
    /// that is paused or has no authorization. Ordinary work is never closed
    /// to (B-8), and nor is any work of a provider in this process (B-3).
    async fn closed_to(
        &self,
        store: &StoreHandle,
        claim: &Claim,
    ) -> Result<Option<&'static str>, Error> {
        let Billing::Remote(price) = self.provider.billing() else {
            return Ok(None);
        };
        let scope_id = claim.key.receipt.tenant.as_str();
        let revision = claim.key.revision;
        let Ok(memory_id) = claim.key.receipt.key.parse::<MemoryId>() else {
            return Ok(None);
        };
        if !is_pass_work(store, scope_id, memory_id, revision).await? {
            return Ok(None);
        }
        let status = EmbeddingSpendRepo::new()
            .status(store, scope_id, revision)
            .await?;
        Ok(match (price, status) {
            (Some(price), Some(status)) if status.currency == price.maximum.currency => {
                status.paused.then_some(CAP_REACHED)
            }
            _ => Some(NOT_AUTHORIZED),
        })
    }

    /// Debit the ceiling of a remote batch of a pass, before it is sent (B-5).
    async fn admit(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        memory_id: MemoryId,
        batch: &[&str],
        now: UnixSeconds,
    ) -> Result<Entry, ProcessError> {
        let Billing::Remote(price) = self.provider.billing() else {
            return Ok(Entry::Free);
        };
        let scope_id = claim.key.receipt.tenant.as_str();
        let marked = is_pass_work(store, scope_id, memory_id, claim.key.revision)
            .await
            .map_err(ProcessError::Infrastructure)?;
        if !marked {
            return Ok(Entry::Free);
        }
        let Some(price) = price else {
            return Ok(Entry::Closed(NOT_AUTHORIZED));
        };
        let debit = BatchDebit {
            scope_id: scope_id.to_owned(),
            revision: claim.key.revision,
            // The attempt number only grows, so a retry is another dispatch.
            batch_id: format!("{memory_id}/{}", claim.attempt),
            ceiling_micros: price
                .ceiling_micros(batch)
                .map_err(|error| ProcessError::item(error, claim))?,
            currency: price.maximum.currency,
        };
        let admission = EmbeddingSpendRepo::new()
            .admit(store, &debit, now)
            .await
            .map_err(|error| match error {
                Error::Validation(_) => ProcessError::item(error, claim),
                error => ProcessError::Infrastructure(error),
            })?;
        Ok(match admission {
            Admission::Admitted => Entry::Debited(debit),
            Admission::CapReached(_) => Entry::Closed(CAP_REACHED),
            Admission::NotAuthorized | Admission::CurrencyMismatch(_) => {
                Entry::Closed(NOT_AUTHORIZED)
            }
        })
    }

    /// Replace the ceiling with what the provider billed, at its maximum
    /// price. A report too large to record keeps the ceiling (D-10).
    async fn settle(
        &self,
        store: &StoreHandle,
        debit: &BatchDebit,
        billed_tokens: Option<u64>,
        now: UnixSeconds,
    ) -> Result<(), ProcessError> {
        let price = match self.provider.billing() {
            Billing::Remote(price) => price,
            Billing::InProcess => None,
        };
        let reported = billed_tokens
            .zip(price)
            .and_then(|(tokens, price)| price.maximum.cost_micros(tokens).ok())
            .filter(|micros| *micros <= MAX_SPEND_MICROS);
        EmbeddingSpendRepo::new()
            .settle(
                store,
                &debit.scope_id,
                debit.revision,
                &debit.batch_id,
                reported,
                now,
            )
            .await
            .map_err(ProcessError::Infrastructure)?;
        Ok(())
    }

    /// Put work of a pass back to wait. It keeps its marker, does not count
    /// against the retry budget and never becomes dead (049 D-17).
    async fn hold(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        class: &str,
        now: UnixSeconds,
    ) -> Result<(), ProcessError> {
        let mut txn = TxnBuilder::new();
        let held = FailureDetail {
            class: class.to_owned(),
            detail: None,
        };
        Work::fail(&mut txn, claim, &held, &HOLD, now).map_err(ProcessError::Infrastructure)?;
        store
            .txn(txn.into_statements())
            .await
            .map_err(ProcessError::Infrastructure)?;
        Ok(())
    }

    async fn defer_inactive_model(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        now: UnixSeconds,
    ) -> Result<(), ProcessError> {
        let mut txn = TxnBuilder::new();
        let terminal = RetryPolicy {
            max_attempts: claim.attempt,
            ..self.config.retry
        };
        Work::fail(
            &mut txn,
            claim,
            &FailureDetail {
                class: "model_deactivated".to_owned(),
                detail: None,
            },
            &terminal,
            now,
        )
        .map_err(ProcessError::Infrastructure)?;
        Work::requeue(&mut txn, &claim.key, now);
        store
            .txn(txn.into_statements())
            .await
            .map_err(ProcessError::Infrastructure)?;
        Ok(())
    }

    async fn complete_empty(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        now: UnixSeconds,
    ) -> Result<(), ProcessError> {
        let mut txn = TxnBuilder::new();
        Work::complete(&mut txn, claim, now);
        stage_unmark(&mut txn, claim);
        store
            .txn(txn.into_statements())
            .await
            .map_err(ProcessError::Infrastructure)?;
        Ok(())
    }

    async fn record_failure(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        error: &Error,
        now: UnixSeconds,
    ) -> Result<bool, Error> {
        let retry = self.provider_retry_policy(store, claim).await?;
        let dead = claim.attempt >= retry.max_attempts;
        let mut txn = TxnBuilder::new();
        Work::fail(
            &mut txn,
            claim,
            &FailureDetail {
                class: error_class(error).to_owned(),
                detail: None,
            },
            &retry,
            now,
        )?;
        if dead {
            stage_unmark(&mut txn, claim);
        }
        store.txn(txn.into_statements()).await?;
        Ok(dead)
    }

    async fn record_expired_budget(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        now: UnixSeconds,
    ) -> Result<(), Error> {
        let terminal = RetryPolicy {
            max_attempts: claim.attempt,
            ..self.config.retry
        };
        let mut txn = TxnBuilder::new();
        Work::fail(
            &mut txn,
            claim,
            &FailureDetail {
                class: "claim_expired".to_owned(),
                detail: None,
            },
            &terminal,
            now,
        )?;
        stage_unmark(&mut txn, claim);
        store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// The retry policy of one item, whose ceiling leaves out the attempts that
    /// say nothing of the provider: those ended by a deactivated model or a
    /// quarantine, and for work of a pass those made before it was last held or
    /// before its cap was last raised (049 D-17), and those before an operator put
    /// the item back (043 D-14). While a pass runs, the time
    /// its authorization changed last is that of the raise.
    async fn provider_retry_policy(
        &self,
        store: &StoreHandle,
        claim: &Claim,
    ) -> Result<RetryPolicy, Error> {
        let given_up = attempts_given_up(store, &claim.key).await?;
        let rows: Vec<AttemptCountRow> = store
            .query_consistent(
                "WITH made AS (
                   SELECT attempt, error_class, started_at FROM rahi_processing_attempt
                   WHERE key_digest = ?1 AND revision = ?2 AND processor = ?3
                     AND processor_revision = ?4)
                 SELECT COUNT(DISTINCT attempt) AS count FROM made
                 WHERE error_class IN ('model_deactivated', 'quarantined')
                    OR attempt <= ?7
                    OR attempt <= (
                      SELECT MAX(attempt) FROM made
                      WHERE error_class IN ('cap_reached', 'not_authorized'))
                    OR started_at <= (
                      SELECT cap.updated FROM embedding_spend AS cap
                      JOIN embedding_pass_marker AS mark
                        ON mark.scope_id = cap.scope_id
                       AND mark.model_revision = cap.model_revision
                      WHERE cap.scope_id = ?5 AND cap.model_revision = ?2
                        AND cap.batch_id = '' AND cap.paused = 0 AND mark.memory_id = ?6)",
                vec![
                    Value::from(claim.key.receipt.key_digest()),
                    Value::Integer(i64::from(claim.key.revision)),
                    Value::from(claim.key.processor.as_str()),
                    Value::from(claim.key.processor_revision.as_str()),
                    Value::from(claim.key.receipt.tenant.as_str()),
                    Value::from(claim.key.receipt.key.as_str()),
                    Value::Integer(i64::from(given_up)),
                ],
            )
            .await?;
        let administrative_attempts = rows.first().map_or(0, |row| row.count);
        let administrative_attempts = u32::try_from(administrative_attempts).map_err(|_| {
            Error::Integrity("embedding administrative attempt count is invalid".to_owned())
        })?;
        let max_attempts = self
            .config
            .retry
            .max_attempts
            .checked_add(administrative_attempts)
            .ok_or_else(|| Error::Integrity("embedding retry ceiling overflowed".to_owned()))?;
        Ok(RetryPolicy {
            max_attempts,
            ..self.config.retry
        })
    }

    /// Hold a quarantined memory's job in the dead letter, or release it when
    /// the memory is no longer quarantined at commit. Returns whether it was
    /// held.
    ///
    /// Admission requeues only a dead job, so a job recorded dead after its
    /// memory was admitted would never run. The release is recorded under the
    /// quarantine class, so it does not count against the provider budget.
    async fn record_quarantine(
        &self,
        store: &StoreHandle,
        claim: &Claim,
        now: UnixSeconds,
    ) -> Result<bool, Error> {
        let memory_id = claim.key.receipt.key.parse::<MemoryId>().map_err(|error| {
            Error::Integrity(format!("embedding work memory id is invalid: {error}"))
        })?;
        let terminal = RetryPolicy {
            max_attempts: claim.attempt,
            ..self.config.retry
        };
        let failure = FailureDetail {
            class: "quarantined".to_owned(),
            detail: None,
        };
        let mut txn = TxnBuilder::new();
        stage_quarantined_memory_guard(&mut txn, claim.key.receipt.tenant.as_str(), memory_id);
        Work::fail(&mut txn, claim, &failure, &terminal, now)?;
        stage_unmark(&mut txn, claim);
        match store.txn(txn.into_statements()).await {
            Ok(_) => Ok(true),
            Err(Error::Conflict(_)) => {
                // The claim fence still applies: a superseded claim conflicts
                // here too and changes nothing.
                let mut txn = TxnBuilder::new();
                Work::fail(&mut txn, claim, &failure, &terminal, now)?;
                Work::requeue(&mut txn, &claim.key, now);
                store.txn(txn.into_statements()).await?;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}

/// Remove the pass marker of work that ends in this transaction (049 B-8).
/// Work whose key names no memory was never marked.
fn stage_unmark(txn: &mut TxnBuilder, claim: &Claim) {
    if let Ok(memory_id) = claim.key.receipt.key.parse::<MemoryId>() {
        let scope_id = claim.key.receipt.tenant.as_str();
        stage_pass_marker_removal(txn, scope_id, memory_id, claim.key.revision);
    }
}

/// The chunks of `memory` the worker sends to its provider, or why it refuses
/// the memory before any provider call.
///
/// The re-embedding preview counts with this same function (spec 049 B-2), so
/// what it reports is what a pass sends.
pub(crate) fn embeddable_chunks(
    chunker: &Chunker,
    dims: u16,
    memory: &Memory,
) -> Result<Vec<Chunk>, Error> {
    let chunks = chunker.split(&memory.body.text)?;
    if chunks.is_empty() {
        return Err(Error::Validation(format!(
            "memory {} has no text to embed",
            memory.id
        )));
    }
    let vector_bytes = chunks
        .len()
        .checked_mul(usize::from(dims))
        .and_then(|values| values.checked_mul(size_of::<f32>()));
    if vector_bytes.is_none_or(|bytes| bytes > MAX_DERIVATIVE_VECTOR_BYTES) {
        return Err(Error::Validation(format!(
            "embedding derivative payload exceeds the {MAX_DERIVATIVE_VECTOR_BYTES}-byte worker limit"
        )));
    }
    Ok(chunks)
}

fn stage_derivative_commit_guards(
    txn: &mut TxnBuilder,
    scope_id: &str,
    memory_id: MemoryId,
    model: &ModelRevision,
) {
    stage_live_memory_guard(txn, scope_id, memory_id);
    txn.push(Statement::with_params(
        "INSERT INTO embedding_model (revision)
         SELECT ?1
         WHERE NOT EXISTS (
             SELECT 1 FROM embedding_model
             WHERE revision = ?1 AND model_id = ?2 AND dims = ?3
               AND normalized = ?4 AND active = 1
         )",
        vec![
            Value::Integer(i64::from(model.revision)),
            Value::from(model.model_id.as_str()),
            Value::Integer(i64::from(model.dims)),
            Value::from(model.normalized),
        ],
    ));
}

/// Build the durable identity for one memory and model revision.
///
/// # Errors
///
/// Rahi validation errors for an invalid scope, memory, or model identity.
pub fn embedding_work_key(
    scope_id: &str,
    memory_id: MemoryId,
    model: &ModelRevision,
) -> Result<ProcessingKey, Error> {
    ProcessingKey::new(
        ReceiptKey::new(scope_id, EMBEDDING_NAMESPACE, memory_id.to_string())?,
        model.revision,
        embedding_processor(model.revision),
        model.model_id.as_str(),
    )
}

/// Stage embedding work in the caller's capture transaction (B-1).
///
/// The processing identity is `(memory_id, model_revision)` and Rahi's
/// unique key makes repeated staging idempotent.
///
/// # Errors
///
/// Rahi validation errors from [`embedding_work_key`].
pub fn stage_embedding(
    txn: &mut TxnBuilder,
    scope_id: &str,
    memory_id: MemoryId,
    model: &ModelRevision,
    now: UnixSeconds,
) -> Result<(), Error> {
    if !model.active {
        return Err(Error::Validation(
            "embedding work requires an active model revision".to_owned(),
        ));
    }
    stage_active_embedding(
        txn,
        scope_id,
        memory_id,
        &ActiveEmbedding {
            model_id: model.model_id.as_str().to_owned(),
            revision: model.revision,
        },
        now,
    )
}

/// Stage embedding work only while the selected memory remains live.
///
/// Re-embedding selects candidates before it opens the staging transaction.
/// This guard rechecks the selection inside that transaction, so erasure or
/// quarantine committed in between aborts the complete batch. If the memory
/// is no longer live, the guard deliberately violates `chunk.chunk_id`'s
/// `NOT NULL` constraint without opening an insert path into `memory`.
///
/// # Errors
///
/// Rahi validation errors from [`stage_embedding`]. The submitted transaction
/// also fails when the memory is absent, erased, or quarantined at commit.
pub fn stage_live_embedding(
    txn: &mut TxnBuilder,
    scope_id: &str,
    memory_id: MemoryId,
    model: &ModelRevision,
    now: UnixSeconds,
) -> Result<(), Error> {
    stage_live_memory_guard(txn, scope_id, memory_id);
    stage_embedding(txn, scope_id, memory_id, model, now)
}

/// Stage one bounded, idempotent re-embedding pass for a target revision.
///
/// The scheduler holds a scope-and-revision lease while it selects live
/// memories without a vector at the target revision and commits their work
/// identities. A cursor allows callers to repeat bounded passes without an
/// unbounded scan. Rahi's processing key makes a repeated pass harmless.
/// Rahi 0.4.0 cannot submit `INSERT` statements through `fenced_txn`, and its
/// lease guard is intentionally private. The pass therefore uses the public
/// lease for serialization and relies on the processing identity for safety
/// if an expired holder overlaps its successor. Both may stage the same key,
/// but `ON CONFLICT DO NOTHING` leaves one durable work item.
///
/// # Errors
///
/// Store, lease, identifier, or configuration errors. `limit` must be in
/// `1..=MAX_REEMBED_BATCH`, and `model` must be active.
pub async fn stage_reembedding_batch(
    store: &StoreHandle,
    scope_id: &str,
    model: &ModelRevision,
    cursor: Option<MemoryId>,
    limit: u32,
    now: UnixSeconds,
) -> Result<ReembeddingBatch, Error> {
    if limit == 0 || limit > MAX_REEMBED_BATCH {
        return Err(Error::Config(format!(
            "re-embedding batch limit must be in 1..={MAX_REEMBED_BATCH}"
        )));
    }
    if !model.active {
        return Err(Error::Validation(
            "re-embedding requires an active target model revision".to_owned(),
        ));
    }
    let lease_key = format!("aicortex.embed.reembed/{scope_id}/{}", model.revision);
    let lease = store.lease(&lease_key).await?;
    let result = reembed_under_lease(store, scope_id, model, cursor, limit, now).await;
    lease.release().await;
    result
}

async fn reembed_under_lease(
    store: &StoreHandle,
    scope_id: &str,
    model: &ModelRevision,
    cursor: Option<MemoryId>,
    limit: u32,
    now: UnixSeconds,
) -> Result<ReembeddingBatch, Error> {
    let spend = EmbeddingSpendRepo::new()
        .status(store, scope_id, model.revision)
        .await?;
    if spend.is_some_and(|status| status.paused) {
        return Err(Error::Conflict(
            "the re-embedding pass is paused at its cost cap; raise the cap first".to_owned(),
        ));
    }
    let after = cursor.map_or_else(String::new, |id| id.to_string());
    let fetch = i64::from(limit).saturating_add(1);
    let rows = memories_missing_embedding(store, scope_id, model.revision, &after, fetch).await?;
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    let active = ActiveEmbedding {
        model_id: model.model_id.as_str().to_owned(),
        revision: model.revision,
    };
    let mut txn = TxnBuilder::new();
    let mut last = None;
    let mut selected = 0_usize;
    let take = usize::try_from(limit).unwrap_or(usize::MAX);
    for memory_id in rows.into_iter().take(take) {
        // Before the work: the marker is written only where no row is (049 D-15).
        stage_pass_marker(&mut txn, scope_id, memory_id, &active)?;
        stage_live_embedding(&mut txn, scope_id, memory_id, model, now)?;
        last = Some(memory_id);
        selected = selected.saturating_add(1);
    }
    let staged = if txn.is_empty() {
        0
    } else {
        let results = store.txn(txn.into_statements()).await?;
        let expected = selected.saturating_mul(4);
        if results.len() != expected {
            return Err(Error::Integrity(format!(
                "embedding staging returned {} results for {selected} memories",
                results.len()
            )));
        }
        let mut staged = 0_u32;
        for result in results.iter().skip(3).step_by(4) {
            match result.rows_affected {
                0 => {}
                1 => staged = staged.saturating_add(1),
                count => {
                    return Err(Error::Integrity(format!(
                        "embedding work staging affected {count} rows"
                    )));
                }
            }
        }
        staged
    };
    Ok(ReembeddingBatch {
        staged,
        cursor: last.or(cursor),
        more,
    })
}

/// Read the scoped queue values required by preflight and metrics.
///
/// Rahi 0.4 exposes processing rows but not a tenant-level queue aggregate,
/// so this adapter binds the scope in its storage predicate.
/// Counts deliberately include every model revision: activating a replacement
/// must not hide unfinished work in the prior revision's durable partition.
/// The prior revision's worker drains that work to a terminal no-op; until it
/// does, preflight continues to report the pending work as an operator-visible
/// defect. Quarantined work is retained in Rahi's dead-letter state for later
/// governed admission, but is reported separately from failed work so a normal
/// gate outcome does not degrade readiness.
///
/// # Errors
///
/// Store errors or negative/corrupt aggregate values.
pub async fn queue_health(
    store: &impl ReadStore,
    scope_id: &str,
    now: UnixSeconds,
) -> Result<QueueHealth, Error> {
    let revision_offset = i64::try_from(EMBEDDING_PROCESSOR.len() + 3)
        .map_err(|_| Error::Integrity("processor prefix is too long".to_owned()))?;
    let row = embedding_queue_counts(
        store,
        scope_id,
        EMBEDDING_NAMESPACE,
        &format!("{EMBEDDING_PROCESSOR}.r[0-9]*"),
        revision_offset,
    )
    .await?;
    let pending = u64::try_from(row.pending)
        .map_err(|_| Error::Integrity("pending embedding work count is negative".to_owned()))?;
    let held = u64::try_from(row.held)
        .map_err(|_| Error::Integrity("held embedding work count is negative".to_owned()))?;
    let dead = u64::try_from(row.dead)
        .map_err(|_| Error::Integrity("dead embedding work count is negative".to_owned()))?;
    let quarantined = u64::try_from(row.quarantined)
        .map_err(|_| Error::Integrity("quarantined embedding work count is negative".to_owned()))?;
    let oldest_pending_age_seconds = row
        .oldest_pending_created_at
        .map(u64::try_from)
        .transpose()
        .map_err(|_| Error::Integrity("embedding work creation time is negative".to_owned()))?
        .map(|created_at| now.get().saturating_sub(created_at));
    Ok(QueueHealth {
        pending,
        held,
        dead,
        quarantined,
        oldest_pending_age_seconds,
    })
}

fn error_class(error: &Error) -> &'static str {
    error.kind()
}

fn elapsed_now(origin: UnixSeconds, started: Instant) -> UnixSeconds {
    UnixSeconds::new(origin.get().saturating_add(started.elapsed().as_secs()))
}

fn same_model_revision(left: &ModelRevision, right: &ModelRevision) -> bool {
    left.model_id == right.model_id
        && left.revision == right.revision
        && left.dims == right.dims
        && left.normalized == right.normalized
}

fn chunk_id(scope_id: &str, memory_id: MemoryId, revision: u32, ordinal: u32) -> String {
    let identity = format!("{scope_id}\u{1f}{memory_id}\u{1f}{revision}\u{1f}{ordinal}");
    identity
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn usize_to_sql(value: usize) -> Result<i64, Error> {
    i64::try_from(value).map_err(|_| Error::Validation(format!("byte offset {value} exceeds i64")))
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
mod tests {
    use std::net::{SocketAddr, TcpListener};
    use std::path::PathBuf;

    use aicortex_types::{
        Actor, ActorId, Importance, MemoryBody, MemoryKind, MemoryParts, Provenance, Scope,
        SourceRef, SourceSystem, TrustClass,
    };
    use rahi_store::{
        EncKey, EncKeys, Store, StoreConfig, StoreSecrets, coordination_set, receipt_set,
    };
    use rahi_types::Sub;

    use super::*;
    use crate::migrations::migration;
    use crate::provider::{ModelId, Vector};

    #[derive(Debug)]
    struct Provider;

    impl EmbeddingProvider for Provider {
        fn id(&self) -> ModelId {
            ModelId::new("test-model").expect("model id")
        }

        fn dims(&self) -> u16 {
            2
        }

        fn normalized(&self) -> bool {
            true
        }

        async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
            batch.iter().map(|_| Vector::new(vec![1.0, 0.0])).collect()
        }

        fn billing(&self) -> Billing {
            Billing::InProcess
        }
    }

    #[derive(Debug, Deserialize)]
    struct StateRow {
        state: String,
    }

    fn free_addr() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").expect("free loopback port");
        listener.local_addr().expect("bound address")
    }

    fn store_config(data_dir: PathBuf) -> StoreConfig {
        StoreConfig {
            node_id: 1,
            nodes: Vec::new(),
            data_dir,
            raft_addr: free_addr(),
            api_addr: free_addr(),
            secrets: StoreSecrets {
                secret_raft: "raft-secret-for-worker-tests".to_owned(),
                secret_api: "api-secret-for-worker-tests".to_owned(),
                enc_keys: EncKeys {
                    active: "test".to_owned(),
                    keys: vec![EncKey {
                        id: "test".to_owned(),
                        key: vec![23_u8; 32],
                    }],
                },
            },
            backup_keep_days: 1,
            s3: None,
        }
    }

    async fn schema(store: &StoreHandle) -> Result<(), Error> {
        store
            .migrate_sets(&[], &[coordination_set(), receipt_set()])
            .await?;
        let text_index = aicortex_store::text_index_migration();
        let memory = "CREATE TABLE memory (scope_id TEXT NOT NULL, id TEXT NOT NULL,
             status TEXT NOT NULL, record TEXT NOT NULL, PRIMARY KEY (scope_id, id))";
        let pass_marker = aicortex_store::embedding_pass_table::migration();
        let spend = aicortex_store::embedding_spend_table::migration();
        for statement in std::iter::once(memory)
            .chain(pass_marker.sql.split(';'))
            .chain(spend.sql.split(';'))
            .chain(migration().sql.split(';'))
            .chain(text_index.sql.split(';'))
            .map(str::trim)
            .filter(|statement| !statement.is_empty())
        {
            store.execute(statement.to_owned(), vec![]).await?;
        }
        Ok(())
    }

    /// A migrated single-voter store, retried on the two setup races of
    /// spec 015 D-34.
    async fn migrated() -> (Store, tempfile::TempDir) {
        let mut last = None;
        for _ in 0..5 {
            let directory = tempfile::tempdir().expect("temporary store directory");
            let store = match Store::open(&store_config(directory.path().join("hiqlite"))).await {
                Ok(store) => store,
                Err(error) if error.message().contains("Address already in use") => {
                    last = Some(error);
                    continue;
                }
                Err(error) => panic!("single-voter store opens: {error}"),
            };
            match schema(&store.handle()).await {
                Ok(()) => return (store, directory),
                Err(error) if error.message().contains("request timed out") => {
                    let _ = store.shutdown().await;
                    last = Some(error);
                }
                Err(error) => panic!("the fixture schema applies: {error}"),
            }
        }
        panic!("the fixture store is ready: {last:?}")
    }

    /// An admission that commits after the worker read `quarantined` and
    /// before it records that must not leave the job dead.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_admission_racing_the_quarantine_record_keeps_the_work() {
        let (node, _directory) = migrated().await;
        let store = node.handle();
        let model = ModelRevision {
            model_id: ModelId::new("test-model").expect("model id"),
            revision: 1,
            dims: 2,
            normalized: true,
            first_seen: UnixSeconds::new(1),
            active: true,
        };
        let at = UnixSeconds::new(2);
        let memory = Memory::new(MemoryParts {
            id: MemoryId::now_v7(),
            scope: Scope::personal(Sub::new("alice")),
            kind: MemoryKind::Observation,
            body: MemoryBody::text("Admitted while the worker was looking."),
            actor: Actor::human(ActorId::new("tester").expect("actor id")),
            provenance: Provenance::captured(
                SourceRef::new(SourceSystem::new("test").expect("source system")),
                at,
                at,
            ),
            trust: TrustClass::Assertion,
            importance: Importance::at(at).expect("importance"),
            created: at,
        });
        let mut txn = TxnBuilder::new();
        ModelRegistry::activate(&mut txn, &model).expect("active model accepted");
        txn.push(Statement::with_params(
            "INSERT INTO memory (scope_id, id, status, record) VALUES ('scope-a', ?1, ?2, ?3)",
            vec![
                Value::from(memory.id.to_string()),
                Value::from(Status::Quarantined.label()),
                Value::from(serde_json::to_string(&memory).expect("memory serializes")),
            ],
        ));
        stage_embedding(&mut txn, "scope-a", memory.id, &model, at).expect("work stages");
        store.txn(txn.into_statements()).await.expect("capture");

        let worker = EmbeddingWorker::new(
            Provider,
            model.clone(),
            Chunker::new(crate::chunk::ChunkConfig {
                threshold_bytes: 256,
                target_bytes: 128,
                overlap_bytes: 16,
                max_chunks_per_memory: 8,
            })
            .expect("chunk config"),
            WorkerConfig {
                batch_size: 4,
                hold_for: Duration::from_secs(5),
                retry: RetryPolicy {
                    max_attempts: 1,
                    base: Duration::from_secs(1),
                    cap: Duration::from_secs(2),
                },
            },
            "racing-worker",
        )
        .expect("worker");
        let claim = Work::next(
            &store,
            EMBEDDING_NAMESPACE,
            &embedding_processor(1),
            "racing-worker",
            Duration::from_secs(5),
            UnixSeconds::new(3),
            1,
        )
        .await
        .expect("claim reads")
        .pop()
        .expect("one job is claimed");

        // The admission, as review performs it, while the job is claimed.
        let mut txn = TxnBuilder::new();
        txn.push(Statement::with_params(
            "UPDATE memory SET status = ?2 WHERE scope_id = 'scope-a' AND id = ?1",
            vec![
                Value::from(memory.id.to_string()),
                Value::from(Status::Active.label()),
            ],
        ));
        stage_embedding(&mut txn, "scope-a", memory.id, &model, UnixSeconds::new(3))
            .expect("admission stages");
        Work::requeue(
            &mut txn,
            &embedding_work_key("scope-a", memory.id, &model).expect("work key"),
            UnixSeconds::new(3),
        );
        store.txn(txn.into_statements()).await.expect("admission");

        // The worker's record of the status it read before the admission. A
        // refusal is as good as a release; the queue state is what matters.
        let _ = worker
            .record_quarantine(&store, &claim, UnixSeconds::new(3))
            .await;
        let rows: Vec<StateRow> = store
            .query_consistent("SELECT state FROM rahi_processing", vec![])
            .await
            .expect("queue reads");
        assert_ne!(rows[0].state, "dead", "the admitted memory's job is dead");

        // One attempt is the whole budget here, so the raced attempt must not
        // have counted against it.
        worker
            .drain(&store, UnixSeconds::new(4))
            .await
            .expect("admitted memory drains");
        let rows: Vec<StateRow> = store
            .query_consistent("SELECT 'vector' AS state FROM embedding", vec![])
            .await
            .expect("embedding reads");
        assert_eq!(rows.len(), 1);
        node.shutdown().await.expect("test store stops");
    }
}

//! What an operator sees of the scopes, and the work given up in one (spec 043
//! B-3).
//!
//! A scope is shown by its id, its owner, its kind and counts. Its name is left
//! out, because a person chose it, and so is the id of every memory: a piece of
//! work has an id of its own.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use aicortex_types::Scope;
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{ProcessingKey, ReceiptKey, StoreHandle, TxnBuilder, Value, Work};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::{Deserialize, Serialize};

use crate::query_capture::{CapturedQuery, MAX_PAGE, MAX_ROWS};
use crate::{
    CoordinationReports, CoordinationWakeups, DecisionOutbox, DeploymentCounts,
    EMBEDDING_NAMESPACE, EMBEDDING_PROCESSOR, EXTRACTION_PROCESSOR, QueryCaptureRepo, ReadStore,
    ReasonCode, embedding_queue_counts, extraction_processor, scope_keys_after,
};

/// The most scopes, or pieces of work, in one answer.
pub const MAX_OPERATOR_PAGE: u32 = 200;

/// Scopes read at once by a walk over all of them.
const SCOPE_PAGE: u32 = 128;

/// Work given up in one scope, by what it was for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DeadCounts {
    /// Embedding work.
    pub embedding: u64,
    /// Extraction work.
    pub extraction: u64,
}

impl DeadCounts {
    /// The counts of one scope, as the metrics and `preflight` count them.
    ///
    /// # Errors
    ///
    /// The store's, or [`Error::Integrity`] for a negative count.
    pub async fn read(store: &impl ReadStore, scope_id: &str) -> Result<Self, Error> {
        Ok(Self {
            embedding: dead(store, scope_id, EMBEDDING_PROCESSOR).await?,
            extraction: dead(store, scope_id, EXTRACTION_PROCESSOR).await?,
        })
    }
}

async fn dead(store: &impl ReadStore, scope_id: &str, stage: &str) -> Result<u64, Error> {
    dead_of(store, scope_id, stage, &format!("{stage}.r[0-9]*")).await
}

/// The dead work of one scope whose processor, a revision of `stage`, matches `glob`.
async fn dead_of(
    store: &impl ReadStore,
    scope_id: &str,
    stage: &str,
    glob: &str,
) -> Result<u64, Error> {
    let offset = i64::try_from(stage.len() + 3)
        .map_err(|_| Error::Integrity("processor prefix is too long".to_owned()))?;
    let queue = embedding_queue_counts(store, scope_id, EMBEDDING_NAMESPACE, glob, offset).await?;
    u64::try_from(queue.dead).map_err(|_| Error::Integrity("a dead count is negative".to_owned()))
}

/// The dead letters of all scopes that an operator can put back in a queue, and
/// whether every scope was read before `budget` was spent.
///
/// They are the ones [`dead_letters`] lists with `can_requeue`: work of the
/// active embedding model and of the extractor at `extractor_version`. Work of
/// an earlier one is left out, because no operator can put it back and it can
/// stay for as long as its memory does.
///
/// # Errors
///
/// The store's, or [`Error::Integrity`] for a negative count.
pub async fn actionable_dead_letters(
    store: &impl ReadStore,
    extractor_version: u32,
    budget: Duration,
) -> Result<(DeadCounts, bool), Error> {
    let started = Instant::now();
    let active: Vec<RevisionRow> = store
        .query(
            "SELECT revision FROM embedding_model WHERE active = 1",
            vec![],
        )
        .await?;
    let embedding = active
        .first()
        .map(|model| format!("{EMBEDDING_PROCESSOR}.r{}", model.revision));
    let extraction = extraction_processor(extractor_version);
    let mut found = DeadCounts::default();
    let mut after: Option<String> = None;
    loop {
        let page = scope_keys_after(store, after.as_deref(), SCOPE_PAGE).await?;
        let Some(last) = page.last().cloned() else {
            return Ok((found, true));
        };
        for scope_id in &page {
            if started.elapsed() >= budget {
                return Ok((found, false));
            }
            if let Some(processor) = &embedding {
                let dead = dead_of(store, scope_id, EMBEDDING_PROCESSOR, processor).await?;
                found.embedding = found.embedding.saturating_add(dead);
            }
            let dead = dead_of(store, scope_id, EXTRACTION_PROCESSOR, &extraction).await?;
            found.extraction = found.extraction.saturating_add(dead);
        }
        after = Some(last);
    }
}

#[derive(Debug, Deserialize)]
struct RevisionRow {
    revision: i64,
}

/// One scope, for the operator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScopeSummary {
    /// The scope's id.
    pub scope_id: String,
    /// The subject that owns it, or none once the scope was erased.
    pub owner: Option<String>,
    /// The kind of scope.
    pub kind: String,
    /// When it was first written to.
    pub created: i64,
    /// Memories, by status.
    pub memories: BTreeMap<String, u64>,
    /// Review items that wait for a person, by kind.
    pub reviews: BTreeMap<String, u64>,
    /// Curation runs on record, by state.
    pub runs: BTreeMap<String, u64>,
    /// Work given up.
    pub dead_letters: DeadCounts,
    /// Coordination requests whose recipients are not woken any more (045 B-4), by
    /// delivery.
    pub dead_deliveries: u64,
    /// Coordination reports it keeps with their bytes, of the 10,000 it may (045 D-49).
    /// Before D-49 this was what `report_lines` is.
    pub reports: u64,
    /// All coordination reports it has a line of, of the 100,000 it may.
    pub report_lines: u64,
}

#[derive(Debug, Deserialize)]
struct ScopeListRow {
    scope_id: String,
    owner: String,
    kind: String,
    created: i64,
}

/// At most `limit` scopes after the id `after`, in the order of their ids.
///
/// # Errors
///
/// [`Error::Validation`] for a limit outside `1..=MAX_OPERATOR_PAGE`; the
/// store's.
pub async fn scope_summaries(
    store: &impl ReadStore,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<ScopeSummary>, Error> {
    let rows: Vec<ScopeListRow> = store
        .query(
            "SELECT scope_id, owner, kind, created FROM scope
             WHERE scope_id > ?1 ORDER BY scope_id LIMIT ?2",
            vec![Value::from(after.unwrap_or("")), page_size(limit)?],
        )
        .await?;
    let mut summaries = Vec::with_capacity(rows.len());
    for row in rows {
        let counts = DeploymentCounts::of_scope(store, &row.scope_id).await?;
        let reports = CoordinationReports::count(store, &row.scope_id).await?;
        summaries.push(ScopeSummary {
            dead_letters: DeadCounts::read(store, &row.scope_id).await?,
            dead_deliveries: CoordinationWakeups::dead(store, &row.scope_id).await?,
            reports: reports.kept,
            report_lines: reports.lines,
            scope_id: row.scope_id,
            owner: (!row.owner.is_empty()).then_some(row.owner),
            kind: row.kind,
            created: row.created,
            memories: counts.memories,
            reviews: counts.reviews,
            runs: counts.runs,
        });
    }
    Ok(summaries)
}

/// A curation run, by id and counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurationRunSummary {
    /// The run.
    pub run_id: String,
    /// The worker.
    pub worker: String,
    /// Its state.
    pub state: String,
    /// When it started.
    pub started: i64,
    /// What it retired.
    pub retired: i64,
    /// What it made.
    pub created: i64,
}

/// A run of a source, by id and counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRunSummary {
    /// The run.
    pub run_id: String,
    /// The source.
    pub source_id: String,
    /// Its state.
    pub state: String,
    /// When it started.
    pub started: i64,
    /// Items read.
    pub seen: i64,
    /// Items stored.
    pub admitted: i64,
    /// Items that replaced an earlier one.
    pub updated: i64,
    /// Items stored before.
    pub merged: i64,
    /// Items held for review.
    pub quarantined: i64,
    /// Items the gate refused.
    pub refused: i64,
    /// Items that could not be read.
    pub unmapped: i64,
}

/// The latest runs of one scope, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScopeRuns {
    /// Runs of its curation workers.
    pub curation: Vec<CurationRunSummary>,
    /// Runs of its sources.
    pub sources: Vec<SourceRunSummary>,
}

/// At most `limit` runs of each sort in one scope, whoever owns it.
///
/// # Errors
///
/// As [`scope_summaries`].
pub async fn scope_runs(
    store: &impl ReadStore,
    scope_id: &str,
    limit: u32,
) -> Result<ScopeRuns, Error> {
    let values = || Ok::<_, Error>(vec![Value::from(scope_id), page_size(limit)?]);
    Ok(ScopeRuns {
        curation: store
            .query(
                "SELECT run_id, worker, state, started, retired, created FROM curation_run
                 WHERE scope_id = ?1 ORDER BY started DESC, run_id DESC LIMIT ?2",
                values()?,
            )
            .await?,
        sources: store
            .query(
                "SELECT run_id, source_id, state, started, seen, admitted, updated, merged,
                        quarantined, refused, unmapped
                 FROM ingest_run
                 WHERE scope_id = ?1 ORDER BY started DESC, run_id DESC LIMIT ?2",
                values()?,
            )
            .await?,
    })
}

fn page_size(limit: u32) -> Result<Value, Error> {
    if limit == 0 || limit > MAX_OPERATOR_PAGE {
        return Err(Error::Validation(format!(
            "limit must be in 1..={MAX_OPERATOR_PAGE}"
        )));
    }
    Ok(Value::Integer(i64::from(limit)))
}

/// A piece of work that used up its attempts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeadLetter {
    /// The id of the work.
    pub id: String,
    /// The stage and its revision, as in `embed.r1`.
    pub processor: String,
    /// The model or the extractor.
    pub processor_revision: String,
    /// How many attempts were made.
    pub attempts: i64,
    /// The class of the last error.
    pub error_class: Option<String>,
    /// When the work was first asked for.
    pub created: i64,
    /// Whether a worker would take it again. Work for a model or an extractor
    /// that is no longer in use would wait for ever.
    pub can_requeue: bool,
}

#[derive(Debug, Deserialize)]
struct AttemptRow {
    attempt: i64,
}

#[derive(Debug, Deserialize)]
struct DeadRow {
    id: String,
    revision: i64,
    processor: String,
    processor_revision: String,
    key: String,
    attempt: i64,
    created_at: i64,
    error_class: Option<String>,
    current: i64,
}

/// The rows that [`embedding_queue_counts`] counts as dead, with the same two
/// exemptions: work of a memory still in quarantine, and an embedding of a
/// replaced model whose memory has a vector under the active one.
const DEAD_SQL: &str = "SELECT * FROM (
      SELECT w.key_digest || ':' || w.processor || ':' || w.processor_revision AS id,
             w.revision, w.processor, w.processor_revision, w.key, w.attempt, w.created_at,
             a.error_class,
             w.processor = ?3 OR (w.processor GLOB 'embed.r*' AND EXISTS (
               SELECT 1 FROM embedding_model AS model
               WHERE model.active = 1 AND model.revision = w.revision)) AS current
      FROM rahi_processing AS w
      LEFT JOIN rahi_processing_attempt AS a
        ON a.key_digest = w.key_digest AND a.revision = w.revision
       AND a.processor = w.processor AND a.processor_revision = w.processor_revision
       AND a.attempt = w.attempt AND a.outcome = 'dead'
      LEFT JOIN memory AS m ON m.scope_id = ?1 AND m.id = w.key
      WHERE w.tenant = ?1 AND w.namespace = ?2 AND w.state = 'dead'
        AND (w.processor GLOB 'embed.r[0-9]*' OR w.processor GLOB 'extract.r[0-9]*')
        AND NOT (COALESCE(a.error_class, '') = 'quarantined'
                 AND COALESCE(m.status, '') = 'quarantined')
        AND NOT (w.processor GLOB 'embed.r*' AND EXISTS (
          SELECT 1 FROM embedding AS e
          JOIN embedding_model AS model ON model.revision = e.model_revision AND model.active = 1
          WHERE e.scope_id = ?1 AND e.memory_id = w.key AND e.model_revision <> w.revision)))
    WHERE id > ?4 AND (?5 = '' OR id = ?5) AND (?6 = 0 OR current)
    ORDER BY id LIMIT ?7";

async fn dead_rows(
    store: &StoreHandle,
    scope_id: &str,
    extractor_version: u32,
    after: &str,
    only: &str,
    current_only: bool,
    limit: Value,
) -> Result<Vec<DeadRow>, Error> {
    store
        .query_consistent(
            DEAD_SQL,
            vec![
                Value::from(scope_id),
                Value::from(EMBEDDING_NAMESPACE),
                Value::from(extraction_processor(extractor_version)),
                Value::from(after),
                Value::from(only),
                Value::Integer(i64::from(current_only)),
                limit,
            ],
        )
        .await
}

/// At most `limit` pieces of dead work of one scope after the id `after`.
/// `extractor_version` is that of the running extractor.
///
/// # Errors
///
/// As [`scope_summaries`].
pub async fn dead_letters(
    store: &StoreHandle,
    scope_id: &str,
    extractor_version: u32,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<DeadLetter>, Error> {
    let after = after.unwrap_or("");
    let limit = page_size(limit)?;
    let rows = dead_rows(store, scope_id, extractor_version, after, "", false, limit).await?;
    Ok(rows
        .into_iter()
        .map(|row| DeadLetter {
            id: row.id,
            processor: row.processor,
            processor_revision: row.processor_revision,
            attempts: row.attempt,
            error_class: row.error_class,
            created: row.created_at,
            can_requeue: row.current != 0,
        })
        .collect())
}

/// The last attempt after which `key` was given up and then put back, or 0. A
/// worker that holds work to a number of attempts counts those after it.
///
/// Work that was put back after a quarantine or a deactivated model was not
/// given up, so it does not count here.
///
/// # Errors
///
/// The store's, or [`Error::Integrity`] for an attempt outside `u32`.
pub async fn attempts_given_up(store: &StoreHandle, key: &ProcessingKey) -> Result<u32, Error> {
    let rows: Vec<AttemptRow> = store
        .query_consistent(
            "SELECT COALESCE(MAX(back.attempt), 0) AS attempt
             FROM rahi_processing_attempt AS back
             JOIN rahi_processing_attempt AS dead
               ON dead.key_digest = back.key_digest AND dead.revision = back.revision
              AND dead.processor = back.processor
              AND dead.processor_revision = back.processor_revision
              AND dead.attempt = back.attempt AND dead.outcome = 'dead'
             WHERE back.key_digest = ?1 AND back.revision = ?2 AND back.processor = ?3
               AND back.processor_revision = ?4 AND back.outcome = 'requeued'
               AND COALESCE(dead.error_class, '') NOT IN ('model_deactivated', 'quarantined')",
            vec![
                Value::from(key.receipt.key_digest()),
                Value::Integer(i64::from(key.revision)),
                Value::from(key.processor.as_str()),
                Value::from(key.processor_revision.as_str()),
            ],
        )
        .await?;
    u32::try_from(rows.first().map_or(0, |row| row.attempt))
        .map_err(|_| Error::Integrity("an attempt is outside u32".to_owned()))
}

/// Put dead work of one scope back in its queue: the piece `only`, or at most
/// [`MAX_OPERATOR_PAGE`] pieces. Work that no worker would take stays.
///
/// The chassis records that the work was put back and goes on counting its
/// attempts; the workers count from there ([`attempts_given_up`]). Returns how many pieces were.
///
/// # Errors
///
/// The store's, or [`Error::Integrity`] for a row that cannot be read.
pub async fn requeue_dead_letters(
    store: &StoreHandle,
    scope_id: &str,
    extractor_version: u32,
    only: Option<&str>,
    now: UnixSeconds,
) -> Result<u64, Error> {
    let only = only.unwrap_or("");
    let limit = page_size(MAX_OPERATOR_PAGE)?;
    let rows = dead_rows(store, scope_id, extractor_version, "", only, true, limit).await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let mut txn = TxnBuilder::new();
    for row in &rows {
        let revision = u32::try_from(row.revision)
            .map_err(|_| Error::Integrity("a work revision is outside u32".to_owned()))?;
        let receipt = ReceiptKey::new(scope_id, EMBEDDING_NAMESPACE, &row.key)?;
        let key = ProcessingKey::new(receipt, revision, &row.processor, &row.processor_revision)?;
        Work::requeue(&mut txn, &key, now);
    }
    // Each piece is two statements: the record of the attempt, then the row,
    // which changes only while it is still dead.
    let done = store.txn(txn.into_statements()).await?;
    let moved = done.iter().skip(1).step_by(2);
    Ok(moved.map(|result| result.rows_affected).sum())
}

/// The Decision kind of an export of captured queries.
pub const KIND_QUERY_EXPORT: &str = "query_capture.export";

/// The captured queries of a scope, for the operator who owns it (041 B-11).
///
/// The Decision names the operator and the number of rows. It is committed
/// before a row is returned, so no row leaves without it.
///
/// # Errors
///
/// [`Error::Unauthorized`] when `by` does not own the scope;
/// [`Error::Integrity`] for a row that does not read back; the store's.
pub async fn export_queries(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sub,
    now: UnixSeconds,
) -> Result<(DecisionId, Vec<CapturedQuery>), Error> {
    if *by != scope.owner {
        return Err(Error::Unauthorized(
            "only the scope's owner exports its captured queries".to_owned(),
        ));
    }
    let mut rows: Vec<CapturedQuery> = Vec::new();
    // A scope that is searched meanwhile gets new rows, so the pages are counted.
    for _ in 0..=MAX_ROWS / MAX_PAGE {
        let page = QueryCaptureRepo::page(store, scope, rows.last(), MAX_PAGE, now).await?;
        if page.is_empty() {
            break;
        }
        rows.extend(page);
    }
    let decision = Decision::new(
        DecisionId::new(format!(
            "{KIND_QUERY_EXPORT}-{}",
            uuid::Uuid::now_v7().simple()
        )),
        DecisionKind::new(KIND_QUERY_EXPORT),
        by.clone(),
        Outcome::Allow,
        "an operator exported captured queries",
    )
    .with_payload(serde_json::json!({
        "scope": scope.to_string(),
        "reason_code": ReasonCode::UserRequest.label(),
        "rows": rows.len(),
    }));
    let staged = DecisionOutbox::stage(scope, &decision, now)?;
    store.txn(vec![staged]).await?;
    Ok((decision.id, rows))
}

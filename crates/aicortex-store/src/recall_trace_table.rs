//! The table a persisted recall trace lives in, and the statement that keeps
//! it true when a scope goes away (spec 018 B-6, D-10).
//!
//! The table lives here, below the recall crate, for the reason the graph's
//! does: scope erasure (spec 014) is in this crate and must reach it, and the
//! crate graph points downward. It is *written* and read by `aicortex-recall`,
//! which owns the trace type; this crate knows only its columns.
//!
//! A row holds ids, scores, and ranks as one JSON document and never a memory
//! body (B-6). It is keyed by the query hash within a scope, and every row
//! carries the instant after which it is no longer read, which is how the
//! retention window of B-6 is enforced.
//!
//! A trace names no erased memory (B-6, D-13). `recall_trace_memory` lists the
//! memories each trace names, so that [`remove_erased`] finds the traces of an
//! erased one without reading them all. Until it has been there, a read leaves
//! the id out itself.

use std::collections::BTreeMap;

use aicortex_types::MemoryId;
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::Error;
use serde::Deserialize;

/// The version that adds the `recall_trace` table, appended by spec 018 under
/// an `extends` edge on spec 012's migration list.
pub const RECALL_TRACE_VERSION: u32 = crate::migrations::CONVERSATION_VERSION + 1;

const RECALL_TRACE_TABLE: &str = "CREATE TABLE recall_trace (
    trace_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    query_hash TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    trace TEXT NOT NULL,
    delivery TEXT
);
CREATE INDEX recall_trace_scope_hash ON recall_trace (scope_id, query_hash, recorded_at DESC);
CREATE INDEX recall_trace_scope_expiry ON recall_trace (scope_id, expires_at)";

/// The migration of [`RECALL_TRACE_VERSION`].
///
/// Not declared additive: an older binary does not remove a scope's traces
/// when it erases the scope, so serving one across this version could keep the
/// ids of erased memories past their scope.
#[must_use]
pub fn recall_trace_migration() -> Migration {
    Migration::new(
        RECALL_TRACE_VERSION,
        "aicortex persisted recall traces",
        RECALL_TRACE_TABLE,
    )
}

/// The version that adds the memories a trace names.
pub const TRACE_MEMORY_VERSION: u32 = crate::query_capture::VERSION + 1;

/// The migration of [`TRACE_MEMORY_VERSION`].
///
/// Additive: an older binary records a trace with `listed` at its default, and
/// [`remove_erased`] lists it later. The rows of a trace go with it, also when
/// an older binary removes it.
#[must_use]
pub fn trace_memory_migration() -> Migration {
    Migration::new(
        TRACE_MEMORY_VERSION,
        "aicortex memories a recall trace names",
        "ALTER TABLE recall_trace ADD COLUMN listed INTEGER NOT NULL DEFAULT 0;
         CREATE INDEX recall_trace_unlisted ON recall_trace (trace_id) WHERE listed = 0;
         CREATE TABLE recall_trace_memory (
            scope_id TEXT NOT NULL,
            memory_id TEXT NOT NULL,
            trace_id TEXT NOT NULL REFERENCES recall_trace (trace_id) ON DELETE CASCADE,
            PRIMARY KEY (scope_id, memory_id, trace_id)
         ) WITHOUT ROWID;
         CREATE INDEX recall_trace_memory_trace ON recall_trace_memory (trace_id)",
    )
    .additive()
}

/// What stands in a trace where the id of an erased memory stood.
pub const ERASED_ID: &str = "erased";

/// How many traces one transaction that takes ids out covers. The largest
/// trace is about 280 KB, and it is written again whole.
pub const TRACE_BATCH: u32 = 20;

/// The values of the two documents of the trace row `t`, and the memories of
/// its scope that are among them as `m`. A tombstone is a memory.
macro_rules! named_in_trace {
    () => {
        "json_tree('[' || t.trace || ',' || COALESCE(t.delivery, 'null') || ']') AS j
         CROSS JOIN memory AS m ON m.scope_id = t.scope_id AND m.id = j.atom"
    };
}

/// The ids of erased memories in the trace row `t`, as a JSON list.
pub const ERASED_IN_TRACE: &str = concat!(
    "(SELECT json_group_array(DISTINCT m.id) FROM ",
    named_in_trace!(),
    " WHERE m.status = 'erased')"
);

/// The traces of the scope `?1` that name an erased memory, each as `id`.
pub(crate) const NAMING_ERASED_SQL: &str = concat!(
    "SELECT n.trace_id AS k, n.trace_id AS id FROM recall_trace_memory n
        JOIN memory g ON g.scope_id = n.scope_id AND g.id = n.memory_id
        WHERE n.scope_id = ?1 AND g.status = 'erased'
     UNION SELECT t.trace_id AS k, t.trace_id AS id FROM recall_trace t
        WHERE t.scope_id = ?1 AND t.listed = 0 AND EXISTS (SELECT 1 FROM ",
    named_in_trace!(),
    " WHERE m.status = 'erased')"
);

/// Take the ids of erased memories out of the traces `?2` of the scope `?1`.
///
/// Each id becomes [`ERASED_ID`], and its entry under `priors`, where it is the
/// key, goes. Every step takes out one id.
pub(crate) const REMOVE_ERASED_SQL: &str = concat!(
    "UPDATE recall_trace AS t SET (trace, delivery) = (
        WITH RECURSIVE gone AS MATERIALIZED (
            SELECT row_number() OVER () AS n, id FROM (SELECT DISTINCT m.id AS id FROM ",
    named_in_trace!(),
    " WHERE m.status = 'erased')),
        step (n, trace, delivery) AS (
            SELECT 0, t.trace, t.delivery
            UNION ALL SELECT gone.n,
                replace(json_remove(step.trace, '$.priors.\"' || gone.id || '\"'),
                    gone.id, 'erased'),
                replace(step.delivery, gone.id, 'erased')
            FROM step JOIN gone ON gone.n = step.n + 1)
        SELECT trace, delivery FROM step ORDER BY n DESC LIMIT 1)
     WHERE t.scope_id = ?1 AND t.trace_id IN (SELECT value FROM json_each(?2))"
);

/// Drop what led to the traces `?2` of the scope `?1`.
pub(crate) const UNLIST_ERASED_SQL: &str = "DELETE FROM recall_trace_memory
     WHERE scope_id = ?1 AND trace_id IN (SELECT value FROM json_each(?2))
        AND EXISTS (SELECT 1 FROM memory g WHERE g.scope_id = ?1
            AND g.id = recall_trace_memory.memory_id AND g.status = 'erased')";

/// List the memories that the traces `?1` name.
const LIST_SQL: &str = concat!(
    "INSERT OR IGNORE INTO recall_trace_memory (scope_id, memory_id, trace_id)
     SELECT t.scope_id, m.id, t.trace_id FROM recall_trace t CROSS JOIN ",
    named_in_trace!(),
    " WHERE t.trace_id IN (SELECT value FROM json_each(?1))"
);

/// Say that the traces `?1` are listed.
const LISTED_SQL: &str = "UPDATE recall_trace SET listed = 1
     WHERE trace_id IN (SELECT value FROM json_each(?1))";

/// Whether the scope `?2` of a trace about to be stored is not erased, for the
/// statement that stores it: an erasure takes the owner's name out of the row,
/// and the first write after it brings the name back (014 D-24).
pub const SCOPE_NOT_ERASED: &str =
    "NOT EXISTS (SELECT 1 FROM scope WHERE scope_id = ?2 AND owner = '')";

/// The latest erasure of the scope `?2` and whether it is done, or NULL.
pub const LATEST_SCOPE_ERASURE: &str = "(SELECT decision_id || ':' || ready
    FROM erasure_receipt WHERE scope_id = ?2 AND target = '')";

/// The traces `?1` whose scope is erased.
const REMOVE_OF_ERASED_SCOPES_SQL: &str = "DELETE FROM recall_trace
     WHERE trace_id IN (SELECT value FROM json_each(?1))
        AND EXISTS (SELECT 1 FROM scope s
            WHERE s.scope_id = recall_trace.scope_id AND s.owner = '')";

/// Stage the list of the memories that a trace names, in the transaction that
/// stores it and after its row.
pub fn stage_listing(txn: &mut TxnBuilder, trace_id: &str) {
    list(txn, &[trace_id]);
}

fn list<T: AsRef<str>>(txn: &mut TxnBuilder, traces: &[T]) {
    let traces = ids(traces);
    for sql in [LIST_SQL, LISTED_SQL] {
        txn.push(Statement::with_params(
            sql,
            vec![Value::from(traces.as_str())],
        ));
    }
}

/// A JSON list of `ids`.
fn ids<T: AsRef<str>>(ids: &[T]) -> String {
    let ids = ids.iter().map(AsRef::as_ref).collect::<Vec<&str>>();
    serde_json::Value::from(ids).to_string()
}

/// What one call of [`remove_erased`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TracePass {
    /// Traces of an erased scope, removed.
    pub removed: u64,
    /// Traces an older binary stored, whose memories are listed now.
    pub listed: u64,
    /// Traces that named an erased memory and do not any more.
    pub cleared: u64,
}

impl TracePass {
    /// Whether there may be more to do.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.removed.max(self.listed).max(self.cleared) >= u64::from(TRACE_BATCH)
    }
}

#[derive(Debug, Deserialize)]
struct TraceRow {
    scope_id: String,
    trace_id: String,
}

/// Remove the traces of erased scopes, and take the ids of erased memories out
/// of the others (B-6): at most [`TRACE_BATCH`] traces of each, after as many
/// that an older binary stored are listed.
///
/// What was handled is not found again, so an interrupted call is made good by
/// the next. The lease keeps two nodes from writing the same traces.
///
/// # Errors
///
/// The store's error.
pub async fn remove_erased(store: &StoreHandle) -> Result<TracePass, Error> {
    let lease = store.lease("aicortex-recall-trace").await?;
    let result = remove_erased_leased(store).await;
    lease.release().await;
    result
}

async fn remove_erased_leased(store: &StoreHandle) -> Result<TracePass, Error> {
    let limit = || vec![Value::from(TRACE_BATCH)];
    let of_erased: Vec<TraceRow> = store
        .query_consistent(
            "SELECT t.scope_id AS scope_id, t.trace_id AS trace_id
             FROM recall_trace t JOIN scope s ON s.scope_id = t.scope_id
             WHERE s.owner = '' LIMIT ?1"
                .to_owned(),
            limit(),
        )
        .await?;
    if !of_erased.is_empty() {
        let traces: Vec<&str> = of_erased.iter().map(|row| row.trace_id.as_str()).collect();
        let traces = Value::from(ids(&traces));
        let remove = Statement::with_params(REMOVE_OF_ERASED_SCOPES_SQL, vec![traces]);
        store.txn(vec![remove]).await?;
    }
    let unlisted: Vec<TraceRow> = store
        .query_consistent(
            "SELECT scope_id, trace_id FROM recall_trace WHERE listed = 0
             ORDER BY trace_id LIMIT ?1"
                .to_owned(),
            limit(),
        )
        .await?;
    if !unlisted.is_empty() {
        let traces: Vec<&str> = unlisted.iter().map(|row| row.trace_id.as_str()).collect();
        let mut txn = TxnBuilder::new();
        list(&mut txn, &traces);
        store.txn(txn.into_statements()).await?;
    }
    let naming: Vec<TraceRow> = store
        .query_consistent(
            "SELECT DISTINCT n.scope_id AS scope_id, n.trace_id AS trace_id
             FROM recall_trace_memory n
             JOIN memory g ON g.scope_id = n.scope_id AND g.id = n.memory_id
             WHERE g.status = 'erased' LIMIT ?1"
                .to_owned(),
            limit(),
        )
        .await?;
    let mut by_scope: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for row in &naming {
        by_scope
            .entry(&row.scope_id)
            .or_default()
            .push(&row.trace_id);
    }
    if !by_scope.is_empty() {
        let mut txn = TxnBuilder::new();
        for (scope, traces) in &by_scope {
            let traces = ids(traces);
            for sql in [REMOVE_ERASED_SQL, UNLIST_ERASED_SQL] {
                txn.push(Statement::with_params(
                    sql,
                    vec![Value::from(*scope), Value::from(traces.as_str())],
                ));
            }
        }
        store.txn(txn.into_statements()).await?;
    }
    Ok(TracePass {
        removed: of_erased.len() as u64,
        listed: unlisted.len() as u64,
        cleared: naming.len() as u64,
    })
}

/// Leave the ids of `erased` memories out of a document of a trace, as
/// [`remove_erased`] leaves them out of the stored one.
pub fn without_erased(document: &mut serde_json::Value, erased: &[MemoryId]) {
    use serde_json::Value as Json;
    let is_erased = |text: &str| erased.iter().any(|id| id.to_string() == text);
    match document {
        Json::String(text) if is_erased(text) => ERASED_ID.clone_into(text),
        Json::Array(values) => {
            for value in values {
                without_erased(value, erased);
            }
        }
        Json::Object(members) => {
            members.retain(|key, _| !is_erased(key));
            for value in members.values_mut() {
                without_erased(value, erased);
            }
        }
        _ => {}
    }
}

/// Remove every trace of a scope (scope erasure, 014 B-8).
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    txn.push(Statement::with_params(
        "DELETE FROM recall_trace WHERE scope_id = ?1",
        vec![Value::from(scope_id)],
    ));
}

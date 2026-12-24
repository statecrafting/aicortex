//! Which embedding work a re-embedding pass staged (spec 049 B-8, D-13).
//!
//! Capture work and pass work share one queue and one identity, and only pass
//! work may be held at a cost cap. A row here says that a pass staged the
//! work of one memory under one model revision. No row means the work is
//! ordinary. Rows hold ids only.
//!
//! The table lives here, below the embed crate, because the migration list
//! and erasure do. A pass writes markers, and the worker reads them before
//! a remote batch and clears them (049 D-16, D-17).

use aicortex_types::MemoryId;
use rahi_store::{Migration, ReceiptKey, Statement, TxnBuilder, Value};
use rahi_types::Error;
use serde::Deserialize;

use crate::embedding_memory::{
    ActiveEmbedding, EMBEDDING_NAMESPACE, ReadStore, embedding_processor,
};

/// The schema version of `embedding_pass_marker` (049 section 2).
pub const VERSION: u32 = crate::import_tables::VERSION + 1;

/// Create `embedding_pass_marker`.
///
/// Not declared additive (spec 046 B-2): an older binary would complete or
/// erase work and leave its marker behind.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex re-embedding pass markers",
        "CREATE TABLE embedding_pass_marker (
            scope_id TEXT NOT NULL,
            memory_id TEXT NOT NULL,
            model_revision INTEGER NOT NULL CHECK (model_revision > 0),
            PRIMARY KEY (scope_id, memory_id, model_revision)
        );",
    )
}

/// The absence checked is of the exact identity `Work::stage_work` conflicts
/// on, in any state, so a marker is written only where staging inserts.
const MARK_SQL: &str = "INSERT INTO embedding_pass_marker (scope_id, memory_id, model_revision)
    SELECT ?1, ?2, ?3
    WHERE NOT EXISTS (
        SELECT 1 FROM rahi_processing
        WHERE key_digest = ?4 AND revision = ?3 AND processor = ?5
          AND processor_revision = ?6)
    ON CONFLICT (scope_id, memory_id, model_revision) DO NOTHING";

const UNMARK_SQL: &str = "DELETE FROM embedding_pass_marker
    WHERE scope_id = ?1 AND memory_id = ?2 AND model_revision = ?3";

const MARKED_SQL: &str = "SELECT COUNT(*) AS count FROM embedding_pass_marker
    WHERE scope_id = ?1 AND memory_id = ?2 AND model_revision = ?3";

const FORGET_SQL: &str = "DELETE FROM embedding_pass_marker
    WHERE scope_id = ?1 AND memory_id IN (SELECT value FROM json_each(?2))";

const ERASE_SCOPE_SQL: &str = "DELETE FROM embedding_pass_marker
    WHERE scope_id = ?1 AND NOT EXISTS (
        SELECT 1 FROM memory
        WHERE memory.scope_id = ?1 AND memory.id = embedding_pass_marker.memory_id
          AND memory.status <> 'erased')";

#[derive(Debug, Deserialize)]
struct CountRow {
    count: i64,
}

/// Mark a memory's embedding work as a pass's, unless its queue row exists.
///
/// Call this **before** staging the work in the same transaction. Statements
/// run in order, so after the work is staged its own row is there and nothing
/// is ever marked. A row left by a capture, in whatever state, is not marked.
///
/// # Errors
///
/// Rahi validation errors for an invalid scope.
pub fn stage_pass_marker(
    txn: &mut TxnBuilder,
    scope_id: &str,
    memory_id: MemoryId,
    model: &ActiveEmbedding,
) -> Result<(), Error> {
    let receipt = ReceiptKey::new(scope_id, EMBEDDING_NAMESPACE, memory_id.to_string())?;
    txn.push(Statement::with_params(
        MARK_SQL,
        vec![
            Value::from(scope_id),
            Value::from(memory_id.to_string()),
            Value::Integer(i64::from(model.revision)),
            Value::from(receipt.key_digest()),
            Value::from(embedding_processor(model.revision)),
            Value::from(model.model_id.as_str()),
        ],
    ));
    Ok(())
}

/// Remove the marker, in the transaction that completes the work or ends it
/// as dead. A retry keeps its marker. Ordinary work has none to remove.
pub fn stage_pass_marker_removal(
    txn: &mut TxnBuilder,
    scope_id: &str,
    memory_id: MemoryId,
    revision: u32,
) {
    txn.push(Statement::with_params(
        UNMARK_SQL,
        marker(scope_id, memory_id, revision),
    ));
}

/// Whether a memory's work under one revision belongs to a pass.
///
/// # Errors
///
/// Store errors.
pub async fn is_pass_work(
    store: &impl ReadStore,
    scope_id: &str,
    memory_id: MemoryId,
    revision: u32,
) -> Result<bool, Error> {
    let rows: Vec<CountRow> = store
        .query_consistent(MARKED_SQL, marker(scope_id, memory_id, revision))
        .await?;
    Ok(rows.first().is_some_and(|row| row.count > 0))
}

/// Remove the markers of `memories`, a JSON list of ids, for every revision:
/// they are erased (014 B-7), or a capture merged into one, which makes its
/// pending work ordinary (049 D-14).
pub fn stage_memories_unmarked(txn: &mut TxnBuilder, scope_id: &str, memories: &str) {
    txn.push(Statement::with_params(
        FORGET_SQL,
        vec![Value::from(scope_id), Value::from(memories)],
    ));
}

/// Remove the markers of a scope being erased (014 B-8), after the batch's
/// tombstones are staged.
///
/// A memory that a later batch will erase keeps its marker: its work is still
/// queued, and unmarked it would pass for ordinary work and escape the cap.
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    txn.push(Statement::with_params(
        ERASE_SCOPE_SQL,
        vec![Value::from(scope_id)],
    ));
}

fn marker(scope_id: &str, memory_id: MemoryId, revision: u32) -> Vec<Value> {
    vec![
        Value::from(scope_id),
        Value::from(memory_id.to_string()),
        Value::Integer(i64::from(revision)),
    ]
}

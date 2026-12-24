//! The review queue's tables (spec 023 B-1, B-5, B-7, D-3).
//!
//! The tables live here, below the curate crate, for the reason spec 015's,
//! 016's and 017's do: the migration list is this crate's, and the curate
//! crate depends on this one, so the list cannot name a migration the curate
//! crate owns. They are written and read by `aicortex-curate`, which owns what
//! a row means.
//!
//! Nothing here holds memory content. A review item names its subject by id
//! (a memory id, or a contradiction id), and a promotion row names the memory
//! and the ledger Decision that raised it; the body is read from `memory` at
//! the moment a person looks, inside 019's envelope. The one free text is what
//! a reviewer wrote when resolving a contradiction, which can repeat a memory,
//! so an erasure reaches it (014 D-25).

use rahi_store::{Migration, Statement, TxnBuilder, Value};

/// The review schema of spec 023.
///
/// Version 14: the next free one after 025's conversation reference (12) and
/// 018's recall traces (13). The list must be contiguous (053 D-9), so a
/// change that lands first takes the number and the other renumbers this
/// constant and nothing else (023 D-3).
pub const REVIEW_VERSION: u32 = 14;

const REVIEW_TABLES: &str = "CREATE TABLE review_item (
    item_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN
        ('quarantine', 'contradiction', 'promotion_request', 'gate_override')),
    subject TEXT NOT NULL,
    created INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open', 'resolved', 'withdrawn')),
    requested_by TEXT,
    resolved_by TEXT,
    resolved_at INTEGER,
    resolution TEXT,
    reason TEXT,
    decision_id TEXT,
    CHECK ((state = 'resolved') = (resolved_by IS NOT NULL)),
    CHECK (state <> 'resolved'
        OR (resolved_at IS NOT NULL AND resolution IS NOT NULL AND decision_id IS NOT NULL))
);
CREATE UNIQUE INDEX review_item_open
    ON review_item (scope_id, kind, subject) WHERE state = 'open';
CREATE INDEX review_item_listing
    ON review_item (scope_id, state, kind, created, item_id);
CREATE TABLE promotion (
    scope_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    promoted_by TEXT NOT NULL,
    promoted_at INTEGER NOT NULL,
    review_due INTEGER NOT NULL,
    PRIMARY KEY (scope_id, memory_id)
);
CREATE INDEX promotion_due ON promotion (scope_id, review_due)";

/// Spec 023's review migration.
///
/// Additive under rahi 036 B-8 (spec 046 B-2): it creates tables and indexes
/// and touches no existing one, and an older binary neither reads nor writes
/// them. A promotion row is never the only record of an instruction-grade
/// memory (the memory's own record carries the promotion), so an older binary
/// that ignores the table cannot widen what a client may act on.
#[must_use]
pub fn review_migration() -> Migration {
    Migration::new(
        REVIEW_VERSION,
        "aicortex review queue and promotion",
        REVIEW_TABLES,
    )
    .additive()
}

/// The schema version of `review_source`.
pub const REVIEW_SOURCE_VERSION: u32 = crate::import_tables::CASCADED_VERSION + 1;

/// The memories that stated a contradiction when it was resolved (014 D-26),
/// by id. For what was resolved before, the ones its edges name now.
///
/// Not additive (spec 046 B-2): an older binary would resolve without writing
/// the list, and erase a memory without reading it.
#[must_use]
pub fn review_source_migration() -> Migration {
    Migration::new(
        REVIEW_SOURCE_VERSION,
        "aicortex memories of a resolved contradiction",
        "CREATE TABLE review_source (
            scope_id TEXT NOT NULL,
            item_id TEXT NOT NULL,
            memory_id TEXT NOT NULL,
            PRIMARY KEY (scope_id, item_id, memory_id)
        );
        CREATE INDEX review_source_memory ON review_source (scope_id, memory_id);
        INSERT INTO review_source (scope_id, item_id, memory_id)
            SELECT DISTINCT r.scope_id, r.item_id, s.memory_id FROM review_item r
            JOIN contradiction c ON c.contradiction_id = r.subject AND c.scope_id = r.scope_id
            JOIN edge_source s ON s.scope_id = c.scope_id AND s.edge_id IN (c.edge_a, c.edge_b)
            WHERE r.kind = 'contradiction' AND r.state = 'resolved' AND r.reason IS NOT NULL",
    )
}

/// List the memories that state the contradiction of `item_id`, in the
/// transaction that resolves it.
pub fn stage_review_sources(txn: &mut TxnBuilder, scope_id: &str, item_id: &str) {
    txn.push(Statement::with_params(
        "INSERT INTO review_source (scope_id, item_id, memory_id)
         SELECT DISTINCT ?1, r.item_id, s.memory_id FROM review_item r
            JOIN contradiction c ON c.contradiction_id = r.subject AND c.scope_id = ?1
            JOIN edge_source s ON s.scope_id = ?1 AND s.edge_id IN (c.edge_a, c.edge_b)
         WHERE r.item_id = ?2 AND r.scope_id = ?1",
        vec![Value::from(scope_id), Value::from(item_id)],
    ));
}

/// Remove what a reviewer wrote about a contradiction that one of the memories
/// in `memories`, a JSON list of ids, stated when it was resolved, and then the
/// list of that item, which serves nothing else (014 D-25, D-26). The
/// resolution, who made it, and its Decision stay.
pub fn stage_forget_reasons(txn: &mut TxnBuilder, scope_id: &str, memories: &str) {
    for sql in [
        "UPDATE review_item SET reason = NULL WHERE scope_id = ?1 AND item_id IN (
            SELECT item_id FROM review_source WHERE scope_id = ?1
                AND memory_id IN (SELECT value FROM json_each(?2)))",
        "DELETE FROM review_source WHERE scope_id = ?1 AND item_id IN (
            SELECT item_id FROM review_source WHERE scope_id = ?1
                AND memory_id IN (SELECT value FROM json_each(?2)))",
    ] {
        txn.push(Statement::with_params(
            sql,
            vec![Value::from(scope_id), Value::from(memories)],
        ));
    }
}

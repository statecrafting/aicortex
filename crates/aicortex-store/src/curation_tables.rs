//! The curation workers' tables (spec 034 B-7, B-8, B-10, B-11).
//!
//! The tables live here, below the curate crate, for the reason spec 023's
//! review tables do: the migration list is this crate's, and erasure, which is
//! also here, must reach them. `aicortex-curate` owns what a worker does.
//!
//! Nothing here holds memory content. Rows carry ids, labels from closed
//! sets, counts, times and digests of ids, and the id and label shapes are
//! checked before they are written.

use rahi_store::{Migration, Statement, TxnBuilder, Value};

/// The curation schema version (034 D-10).
pub const CURATION_VERSION: u32 = crate::webhook_tables::VERSION + 1;

const CURATION_TABLES: &str = "CREATE TABLE curation_worker (
    scope_id TEXT NOT NULL,
    worker TEXT NOT NULL CHECK (worker IN
        ('atomize', 'consolidate', 'enrich', 'expire', 'digest')),
    enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    retirement_limit INTEGER NOT NULL CHECK (retirement_limit >= 0),
    window_secs INTEGER NOT NULL CHECK (window_secs > 0),
    share_percent INTEGER NOT NULL CHECK (share_percent BETWEEN 0 AND 100),
    share_floor INTEGER NOT NULL CHECK (share_floor >= 0),
    thresholds TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    updated INTEGER NOT NULL,
    PRIMARY KEY (scope_id, worker)
);
CREATE TABLE curation_budget (
    scope_id TEXT NOT NULL PRIMARY KEY,
    unit_limit INTEGER NOT NULL CHECK (unit_limit >= 0),
    period_secs INTEGER NOT NULL CHECK (period_secs > 0),
    period_start INTEGER NOT NULL DEFAULT 0,
    used INTEGER NOT NULL DEFAULT 0 CHECK (used >= 0)
);
CREATE TABLE curation_run (
    run_id TEXT NOT NULL PRIMARY KEY,
    scope_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN
        ('running', 'held', 'completed', 'exhausted', 'failed')),
    hold_reason TEXT CHECK (hold_reason IN
        ('retirement_limit', 'retirement_share', 'empty_result')),
    plan_digest TEXT NOT NULL,
    partial INTEGER NOT NULL CHECK (partial IN (0, 1)),
    planned_retirements INTEGER NOT NULL,
    planned_creations INTEGER NOT NULL,
    window_used INTEGER NOT NULL,
    valve_limit INTEGER NOT NULL,
    live_outputs INTEGER NOT NULL,
    released_plan TEXT,
    retired INTEGER NOT NULL DEFAULT 0,
    created INTEGER NOT NULL DEFAULT 0,
    started INTEGER NOT NULL,
    finished INTEGER,
    CHECK ((state = 'held') = (hold_reason IS NOT NULL)),
    CHECK ((state = 'running') = (finished IS NULL)),
    CHECK (retired <= planned_retirements)
);
CREATE INDEX curation_run_state ON curation_run (scope_id, worker, state, started);
CREATE TABLE curation_action (
    seq INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN
        ('create', 'supersede', 'expire', 'quarantine', 'reclassify')),
    subject_kind TEXT NOT NULL CHECK (subject_kind IN ('memory', 'edge', 'derived')),
    subject TEXT NOT NULL,
    prior_status TEXT,
    prior_by TEXT,
    new_status TEXT NOT NULL,
    new_by TEXT,
    retires INTEGER NOT NULL CHECK (retires IN (0, 1)),
    at INTEGER NOT NULL,
    UNIQUE (run_id, subject_kind, subject, action),
    CHECK ((action = 'create') = (prior_status IS NULL))
);
CREATE INDEX curation_action_run ON curation_action (scope_id, run_id, seq);
CREATE INDEX curation_action_window ON curation_action (scope_id, worker, at) WHERE retires = 1;
CREATE INDEX curation_action_output
    ON curation_action (scope_id, worker, subject_kind, subject) WHERE action = 'create';
CREATE TABLE curation_held_plan (
    run_id TEXT NOT NULL PRIMARY KEY,
    scope_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    plan_digest TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open', 'released', 'consumed')),
    held INTEGER NOT NULL,
    released_by TEXT,
    released_at INTEGER,
    decision_id TEXT,
    consumed_run TEXT,
    CHECK ((state = 'open') = (decision_id IS NULL)),
    CHECK ((decision_id IS NULL) = (released_by IS NULL)),
    CHECK ((decision_id IS NULL) = (released_at IS NULL)),
    CHECK ((state = 'consumed') = (consumed_run IS NOT NULL))
);
CREATE UNIQUE INDEX curation_held_plan_waiting
    ON curation_held_plan (scope_id, worker, plan_digest) WHERE state <> 'consumed';
CREATE TABLE review_item_034 (
    item_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN
        ('quarantine', 'contradiction', 'promotion_request', 'gate_override',
         'near_duplicate', 'stale_memory', 'held_run')),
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
INSERT INTO review_item_034
    (rowid, item_id, scope_id, kind, subject, created, state, requested_by, resolved_by,
     resolved_at, resolution, reason, decision_id)
    SELECT rowid, item_id, scope_id, kind, subject, created, state, requested_by, resolved_by,
           resolved_at, resolution, reason, decision_id FROM review_item;
DROP TABLE review_item;
ALTER TABLE review_item_034 RENAME TO review_item;
CREATE UNIQUE INDEX review_item_open
    ON review_item (scope_id, kind, subject) WHERE state = 'open';
CREATE INDEX review_item_listing
    ON review_item (scope_id, state, kind, created, item_id);
CREATE TABLE decision_ref_034 (
    scope_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN
        ('quarantine', 'review_admit', 'review_decline', 'review_acknowledge',
         'promote', 'demote', 'lapse', 'erase', 'curate')),
    created INTEGER NOT NULL,
    PRIMARY KEY (scope_id, memory_id, decision_id)
);
INSERT INTO decision_ref_034 (rowid, scope_id, memory_id, decision_id, kind, created)
    SELECT rowid, scope_id, memory_id, decision_id, kind, created FROM decision_ref;
DROP TABLE decision_ref;
ALTER TABLE decision_ref_034 RENAME TO decision_ref";

/// Spec 034's migration.
///
/// Not additive (spec 046 B-2): an older binary refuses to read a review item
/// whose kind it does not know, and does not remove curation rows when it
/// erases a scope. `review_item` and `decision_ref` are rebuilt because SQLite
/// cannot widen a `CHECK` in place. Every row is copied with its rowid, which
/// is the order a memory's history lists its Decisions in (024 B-4).
#[must_use]
pub fn curation_migration() -> Migration {
    Migration::new(CURATION_VERSION, "aicortex curation runs", CURATION_TABLES)
}

/// Remove a scope's curation rows and the review items they raised (scope
/// erasure, 014 B-8). With the configuration gone every worker is off, so a
/// worker still running can start, spend and record nothing more.
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    for table in [
        "curation_worker",
        "curation_budget",
        "curation_action",
        "curation_held_plan",
        "curation_run",
    ] {
        txn.push(Statement::with_params(
            format!("DELETE FROM {table} WHERE scope_id = ?1"),
            vec![Value::from(scope_id)],
        ));
    }
    txn.push(Statement::with_params(
        "DELETE FROM review_item WHERE scope_id = ?1
         AND kind IN ('near_duplicate', 'stale_memory', 'held_run')",
        vec![Value::from(scope_id)],
    ));
}

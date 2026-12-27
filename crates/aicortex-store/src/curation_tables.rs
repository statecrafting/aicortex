//! The curation workers' tables and their configuration (spec 034 B-8, B-10,
//! B-11); the runs recorded in them are `curation_runs`.
//!
//! The tables live here, below the curate crate, for the reason spec 023's
//! review tables do: the migration list is this crate's, and erasure, which is
//! also here, must reach them. `aicortex-curate` owns what a worker does.
//!
//! Nothing here holds memory content. Rows carry ids, labels from closed
//! sets, counts, times and digests of ids, and the id and label shapes are
//! checked before they are written.

use std::collections::BTreeMap;

use aicortex_types::Scope;
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::ScopeId;
use crate::curation_runs::check_id;
use crate::scope_repo::seconds_to_sql;

/// The curation schema version (034 D-10).
pub const CURATION_VERSION: u32 = crate::webhook_tables::VERSION + 1;

/// The version that adds a worker's position (034 D-25).
pub const CURATION_POSITION_VERSION: u32 = crate::review_tables::REVIEW_SOURCE_VERSION + 1;

/// The version that admits an enrichment's review items (034 D-37).
pub const REVIEW_KINDS_VERSION: u32 = CURATION_POSITION_VERSION + 1;

/// Units a scope may spend per period when it configured none (B-10, D-14).
pub const DEFAULT_BUDGET_UNITS: u32 = 10_000;

/// The default budget period and valve window: 24 hours (B-10, B-11).
pub const DEFAULT_WINDOW_SECS: u32 = 86_400;

/// The longest window or period a scope may configure: 366 days.
pub const MAX_WINDOW_SECS: u32 = 366 * 86_400;

/// The most named thresholds one worker's configuration holds.
const MAX_THRESHOLDS: usize = 16;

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

/// The table of how far a worker has come (D-25).
///
/// Not additive (spec 046 B-2): an older binary would erase a scope and leave
/// its position.
#[must_use]
pub fn curation_position_migration() -> Migration {
    Migration::new(
        CURATION_POSITION_VERSION,
        "aicortex curation positions",
        "CREATE TABLE curation_position (
            scope_id TEXT NOT NULL,
            worker TEXT NOT NULL,
            at INTEGER NOT NULL,
            id TEXT NOT NULL,
            PRIMARY KEY (scope_id, worker)
        )",
    )
}

const REVIEW_KINDS: &str = "CREATE TABLE review_item_034 (
    item_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN
        ('quarantine', 'contradiction', 'promotion_request', 'gate_override',
         'near_duplicate', 'stale_memory', 'held_run', 'stated_end', 'wrong_kind')),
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
    ON review_item (scope_id, state, kind, created, item_id)";

/// The review items an enrichment asks a person with (B-4, D-37): whether a
/// memory ends when its text says, and whether it is of another kind. Nothing
/// opens the second yet; it is admitted here because widening the `CHECK`
/// rebuilds the table, as [`curation_migration`] does and under the same
/// temporary name, so a host has no further name to avoid.
///
/// Not additive (spec 046 B-2): an older binary refuses to read a review item
/// whose kind it does not know.
#[must_use]
pub fn review_kinds_migration() -> Migration {
    Migration::new(
        REVIEW_KINDS_VERSION,
        "aicortex review items for enrichment",
        REVIEW_KINDS,
    )
}

/// The last item a worker has dealt with, in the order it reads them (B-1).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Position {
    /// The item's time.
    pub at: i64,
    /// Its id.
    pub id: String,
}

/// A closed vocabulary stored as text.
macro_rules! labels {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident => $label:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name { $($(#[$doc])* $variant,)+ }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The value the column holds.
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $label,)+ }
            }

            pub(crate) fn read(text: &str) -> Result<Self, Error> {
                Self::ALL.iter().copied().find(|value| value.label() == text).ok_or_else(|| {
                    Error::Integrity(concat!("a curation row has an unknown ", stringify!($name)).to_owned())
                })
            }
        }
    };
}

pub(crate) use labels;

labels! {
    /// The five workers (B-2 to B-6).
    Worker {
        /// Splits a long memory (B-2).
        Atomize => "atomize",
        /// Merges near-duplicates (B-3).
        Consolidate => "consolidate",
        /// Fills structure the extractor missed (B-4).
        Enrich => "enrich",
        /// Expires and flags stale memories (B-5).
        Expire => "expire",
        /// Summarizes a period (B-6).
        Digest => "digest",
    }
}

/// The extractor every digest names (034 B-6), by which search and the other
/// workers know one.
pub const DIGESTER: &str = "curate.digest";

/// The extractor every part of a split memory names (034 B-2), by which an
/// erasure of the memory finds them (014 B-8).
pub const ATOMIZER: &str = "curate.atomize";

/// Every extractor name that belongs to this instance's own curators. An
/// archive cannot bring a memory in under one of them (042 D-43).
pub const CURATORS: [&str; 2] = [DIGESTER, ATOMIZER];

/// The retirement valve of one `(scope, worker)` (B-11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Valve {
    /// The most retirements in any window.
    pub retirement_limit: u32,
    /// The window, in seconds.
    pub window_secs: u32,
    /// The most of the worker's live outputs a window may retire, in percent.
    pub share_percent: u32,
    /// Retirements a window allows whatever the share comes to, and never more
    /// than `retirement_limit`: a floor at or above it leaves only that limit.
    pub share_floor: u32,
}

impl Default for Valve {
    fn default() -> Self {
        Self {
            retirement_limit: 100,
            window_secs: DEFAULT_WINDOW_SECS,
            share_percent: 20,
            share_floor: 25,
        }
    }
}

/// One worker's configuration in one scope (B-8). The default is off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerConfig {
    /// Whether the worker may run.
    pub enabled: bool,
    /// Its retirement valve.
    pub valve: Valve,
    /// Its own thresholds by name; the worker defines what a name means.
    pub thresholds: BTreeMap<String, i64>,
}

#[derive(Deserialize)]
struct ConfigRow {
    enabled: i64,
    retirement_limit: u32,
    window_secs: u32,
    share_percent: u32,
    share_floor: u32,
    thresholds: String,
}

/// The curation record. Every statement names its scope (012 B-3).
#[derive(Clone, Copy, Debug, Default)]
pub struct CurationRepo;

impl CurationRepo {
    /// Write one worker's configuration (B-8). The caller has established
    /// that `by` may configure the scope.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a window, share or threshold out of range;
    /// the store's error.
    pub async fn configure(
        store: &StoreHandle,
        scope: &Scope,
        worker: Worker,
        config: &WorkerConfig,
        by: &Sub,
        now: UnixSeconds,
    ) -> Result<(), Error> {
        check_window(config.valve.window_secs)?;
        if config.valve.share_percent > 100 {
            return Err(Error::Validation(
                "a retirement share is at most 100 percent".to_owned(),
            ));
        }
        if config.thresholds.len() > MAX_THRESHOLDS {
            return Err(Error::Validation(format!(
                "a worker takes at most {MAX_THRESHOLDS} thresholds"
            )));
        }
        for name in config.thresholds.keys() {
            check_label(name)?;
        }
        let thresholds = serde_json::to_string(&config.thresholds)
            .map_err(|_| Error::Validation("thresholds do not serialize".to_owned()))?;
        store
            .txn(vec![Statement::with_params(
                "INSERT INTO curation_worker (scope_id, worker, enabled, retirement_limit,
                     window_secs, share_percent, share_floor, thresholds, updated_by, updated)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (scope_id, worker) DO UPDATE SET
                     enabled = excluded.enabled, retirement_limit = excluded.retirement_limit,
                     window_secs = excluded.window_secs, share_percent = excluded.share_percent,
                     share_floor = excluded.share_floor, thresholds = excluded.thresholds,
                     updated_by = excluded.updated_by, updated = excluded.updated",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(worker.label()),
                    Value::from(i64::from(config.enabled)),
                    Value::from(config.valve.retirement_limit),
                    Value::from(config.valve.window_secs),
                    Value::from(config.valve.share_percent),
                    Value::from(config.valve.share_floor),
                    Value::from(thresholds),
                    Value::from(by.as_str()),
                    Value::Integer(seconds_to_sql(now)),
                ],
            )])
            .await?;
        Ok(())
    }

    /// How far `worker` has come in the scope, the start when it never ran.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn position(
        store: &StoreHandle,
        scope: &Scope,
        worker: Worker,
    ) -> Result<Position, Error> {
        let rows: Vec<Position> = store
            .query_consistent(
                "SELECT at, id FROM curation_position WHERE scope_id = ?1 AND worker = ?2",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(worker.label()),
                ],
            )
            .await?;
        Ok(rows.into_iter().next().unwrap_or_default())
    }

    /// Stage that the worker of `run` has come to `position`. A run that has
    /// ended yields no worker, which aborts the transaction.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a value that is not an id.
    pub fn stage_position(
        txn: &mut TxnBuilder,
        scope: &Scope,
        run: &str,
        position: &Position,
    ) -> Result<(), Error> {
        check_id(&position.id)?;
        txn.push(Statement::with_params(
            "INSERT INTO curation_position (scope_id, worker, at, id)
             VALUES (?1, (SELECT worker FROM curation_run
                 WHERE scope_id = ?1 AND run_id = ?2 AND state = 'running'), ?3, ?4)
             ON CONFLICT (scope_id, worker) DO UPDATE SET at = excluded.at, id = excluded.id",
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::from(run),
                Value::Integer(position.at),
                Value::from(position.id.as_str()),
            ],
        ));
        Ok(())
    }

    /// One worker's configuration; absent means off, with the defaults (B-8).
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] for thresholds that do not decode; the store's
    /// error.
    pub async fn config(
        store: &StoreHandle,
        scope: &Scope,
        worker: Worker,
    ) -> Result<WorkerConfig, Error> {
        let rows: Vec<ConfigRow> = store
            .query_consistent(
                "SELECT enabled, retirement_limit, window_secs, share_percent, share_floor,
                        thresholds
                 FROM curation_worker WHERE scope_id = ?1 AND worker = ?2",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(worker.label()),
                ],
            )
            .await?;
        let Some(row) = rows.into_iter().next() else {
            return Ok(WorkerConfig::default());
        };
        Ok(WorkerConfig {
            enabled: row.enabled == 1,
            valve: Valve {
                retirement_limit: row.retirement_limit,
                window_secs: row.window_secs,
                share_percent: row.share_percent,
                share_floor: row.share_floor,
            },
            thresholds: serde_json::from_str(&row.thresholds)
                .map_err(|_| Error::Integrity("curation thresholds do not decode".to_owned()))?,
        })
    }

    /// Who last configured `worker` in the scope: the subject its runs follow
    /// from (D-18). None when nobody did, or the scope was erased.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn configured_by(
        store: &StoreHandle,
        scope: &Scope,
        worker: Worker,
    ) -> Result<Option<Sub>, Error> {
        #[derive(Deserialize)]
        struct By {
            updated_by: String,
        }
        let rows: Vec<By> = store
            .query_consistent(
                "SELECT updated_by FROM curation_worker WHERE scope_id = ?1 AND worker = ?2",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(worker.label()),
                ],
            )
            .await?;
        Ok(rows.into_iter().next().map(|row| Sub::new(row.updated_by)))
    }

    /// The next `limit` scopes after `after` in which a worker is enabled. Ids
    /// only, for the schedule; the caller resolves each through the scope
    /// repository.
    ///
    /// # Errors
    ///
    /// Store errors.
    pub async fn enabled_scopes(
        store: &StoreHandle,
        after: &str,
        limit: u32,
    ) -> Result<Vec<String>, Error> {
        #[derive(Deserialize)]
        struct ScopeRow {
            scope_id: String,
        }
        let rows: Vec<ScopeRow> = store
            .query_consistent(
                "SELECT DISTINCT scope_id FROM curation_worker
                 WHERE enabled = 1 AND scope_id > ?1 ORDER BY scope_id LIMIT ?2",
                vec![Value::from(after), Value::Integer(i64::from(limit))],
            )
            .await?;
        Ok(rows.into_iter().map(|row| row.scope_id).collect())
    }

    /// Set the scope's budget per period, keeping what the current period
    /// already spent (B-10).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a period out of range; the store's error.
    pub async fn set_budget(
        store: &StoreHandle,
        scope: &Scope,
        units: u32,
        period_secs: u32,
    ) -> Result<(), Error> {
        check_window(period_secs)?;
        store
            .txn(vec![Statement::with_params(
                "INSERT INTO curation_budget (scope_id, unit_limit, period_secs)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (scope_id) DO UPDATE SET
                     unit_limit = excluded.unit_limit, period_secs = excluded.period_secs",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(units),
                    Value::from(period_secs),
                ],
            )])
            .await?;
        Ok(())
    }
}

/// Remove a scope's curation rows and every review item of it (scope erasure,
/// 014 B-9). With the configuration gone every worker is off, so a
/// worker still running can start, spend and record nothing more.
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    for table in [
        "curation_worker",
        "curation_budget",
        "curation_position",
        "curation_action",
        "curation_held_plan",
        "curation_run",
        "review_source",
        "review_item",
    ] {
        txn.push(Statement::with_params(
            format!("DELETE FROM {table} WHERE scope_id = ?1"),
            vec![Value::from(scope_id)],
        ));
    }
}

pub(crate) fn check_window(secs: u32) -> Result<(), Error> {
    if (1..=MAX_WINDOW_SECS).contains(&secs) {
        return Ok(());
    }
    Err(Error::Validation(format!(
        "a curation window is 1 to {MAX_WINDOW_SECS} seconds"
    )))
}

pub(crate) fn check_label(text: &str) -> Result<(), Error> {
    if (1..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
        return Ok(());
    }
    Err(Error::Validation(
        "a curation label is lowercase letters and underscores".to_owned(),
    ))
}

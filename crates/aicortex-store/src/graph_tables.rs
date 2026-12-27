//! The graph's tables and the statements that keep them true when a memory
//! goes away (spec 017 B-1 to B-10, D-1).
//!
//! The tables live here, below the graph crate, for the reason spec 015's and
//! 016's do: erasure (spec 014) is in this crate and must reach them, and the
//! crate graph points downward. They are *written* by `aicortex-graph`, which
//! owns resolution and extraction, and *released* here, by every path that
//! erases a memory or a scope.
//!
//! Every graph row is derived. `mention` and `edge_source` are the only rows
//! that name a memory, so they are the rows erasure removes per memory (017
//! FR-006); an edge whose last source is gone is marked `origin_erased` rather
//! than deleted, so the record of what was believed survives without its
//! evidence. A name or a literal that only erased memories stated goes with
//! them, and its row stays (017 B-11).

use aicortex_types::MemoryId;
use rahi_store::{
    Migration, ProcessingKey, ReceiptKey, Statement, StoreHandle, TxnBuilder, Value, Work,
};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::embedding_memory::EMBEDDING_NAMESPACE;

/// The graph schema of spec 017, appended under an `extends` edge on spec
/// 012's migration list.
pub const GRAPH_VERSION: u32 = 11;

/// Rahi processor name holding extraction jobs, beside embedding's `embed`
/// in the same namespace (017 B-7).
pub const EXTRACTION_PROCESSOR: &str = "extract";

/// The edge status that records an edge whose last source memory was erased
/// (017 FR-006).
pub const ORIGIN_ERASED: &str = "origin_erased";

const GRAPH_TABLES: &str = "CREATE TABLE entity (
    entity_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    canonical TEXT NOT NULL,
    first_seen INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    merged_into TEXT,
    merged_at INTEGER,
    vector_model TEXT,
    vector_revision INTEGER,
    vector_dims INTEGER,
    vector_normalized INTEGER,
    vector BLOB
);
CREATE INDEX entity_scope_kind ON entity (scope_id, kind, merged_into);
CREATE TABLE entity_alias (
    scope_id TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    alias TEXT NOT NULL,
    normalized TEXT NOT NULL,
    PRIMARY KEY (scope_id, entity_id, alias)
);
CREATE INDEX entity_alias_lookup ON entity_alias (scope_id, alias);
CREATE INDEX entity_alias_normalized ON entity_alias (scope_id, normalized);
CREATE TABLE entity_merge (
    merge_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    survivor TEXT NOT NULL,
    absorbed TEXT NOT NULL,
    merged_at INTEGER NOT NULL,
    retain_until INTEGER NOT NULL,
    reversed_at INTEGER
);
CREATE INDEX entity_merge_scope ON entity_merge (scope_id, absorbed);
CREATE TABLE mention (
    scope_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    byte_start INTEGER NOT NULL,
    byte_end INTEGER NOT NULL,
    confidence INTEGER NOT NULL CHECK (confidence BETWEEN 0 AND 1000),
    extractor TEXT NOT NULL,
    extractor_version INTEGER NOT NULL,
    PRIMARY KEY (scope_id, memory_id, byte_start, byte_end)
);
CREATE INDEX mention_entity ON mention (scope_id, entity_id);
CREATE TABLE edge (
    edge_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    subject TEXT NOT NULL,
    predicate TEXT NOT NULL,
    object_entity TEXT,
    object_literal TEXT,
    confidence INTEGER NOT NULL CHECK (confidence BETWEEN 0 AND 1000),
    extractor TEXT NOT NULL,
    extractor_version INTEGER NOT NULL,
    valid_from INTEGER NOT NULL,
    valid_until INTEGER,
    status TEXT NOT NULL CHECK (status IN ('active', 'superseded', 'origin_erased')),
    created INTEGER NOT NULL,
    CHECK ((object_entity IS NULL) <> (object_literal IS NULL))
);
CREATE UNIQUE INDEX edge_active_fact
    ON edge (scope_id, subject, predicate, COALESCE(object_entity, ''), COALESCE(object_literal, ''))
    WHERE status = 'active';
CREATE INDEX edge_subject ON edge (scope_id, subject, status);
CREATE INDEX edge_object ON edge (scope_id, object_entity, status);
CREATE TABLE edge_source (
    scope_id TEXT NOT NULL,
    edge_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    PRIMARY KEY (scope_id, edge_id, memory_id)
);
CREATE INDEX edge_source_memory ON edge_source (scope_id, memory_id);
CREATE TABLE contradiction (
    contradiction_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    edge_a TEXT NOT NULL,
    edge_b TEXT NOT NULL,
    subject TEXT NOT NULL,
    predicate TEXT NOT NULL,
    detected INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    UNIQUE (scope_id, edge_a, edge_b)
);
CREATE TABLE extraction (
    scope_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    extractor TEXT NOT NULL,
    extractor_version INTEGER NOT NULL,
    rejected INTEGER NOT NULL DEFAULT 0,
    at INTEGER NOT NULL,
    PRIMARY KEY (scope_id, memory_id, extractor_version)
)";

/// Spec 017's graph migration.
///
/// Not additive (spec 046 B-2): an older binary does not release mentions and
/// edge sources when it erases a memory, so serving one across this version
/// could keep the derivatives of erased content.
#[must_use]
pub fn graph_migration() -> Migration {
    Migration::new(
        GRAPH_VERSION,
        "aicortex entities, aliases, mentions, typed edges",
        GRAPH_TABLES,
    )
}

/// The schema version of `extraction.dropped_mentions` (spec 017 D-13).
pub const DROPPED_MENTIONS_VERSION: u32 = crate::embedding_pass_table::VERSION + 1;

/// Add the count of dropped mentions; earlier extractions read as zero.
#[must_use]
pub fn dropped_mentions_migration() -> Migration {
    Migration::new(
        DROPPED_MENTIONS_VERSION,
        "aicortex dropped mention counts",
        "ALTER TABLE extraction ADD COLUMN dropped_mentions INTEGER NOT NULL DEFAULT 0",
    )
    .additive()
}

/// Rahi processor partition for one extractor version.
#[must_use]
pub fn extraction_processor(version: u32) -> String {
    format!("{EXTRACTION_PROCESSOR}.r{version}")
}

/// The durable identity of one memory's extraction at one extractor version
/// (017 B-7): idempotent per `(memory_id, extractor_version)`.
///
/// # Errors
///
/// Rahi validation errors for an invalid scope, memory, or extractor name.
pub fn extraction_key(
    scope_id: &str,
    memory_id: MemoryId,
    extractor: &str,
    version: u32,
) -> Result<ProcessingKey, Error> {
    ProcessingKey::new(
        ReceiptKey::new(scope_id, EMBEDDING_NAMESPACE, memory_id.to_string())?,
        version,
        extraction_processor(version),
        extractor,
    )
}

/// Stage extraction work for one memory into the caller's transaction.
///
/// # Errors
///
/// As [`extraction_key`].
pub fn stage_extraction(
    txn: &mut TxnBuilder,
    scope_id: &str,
    memory_id: MemoryId,
    extractor: &str,
    version: u32,
    now: UnixSeconds,
) -> Result<(), Error> {
    let key = extraction_key(scope_id, memory_id, extractor, version)?;
    Work::stage_work(txn, &key, now);
    Ok(())
}

/// The entities the memories of `?2` mention.
macro_rules! touched {
    () => {
        "SELECT entity_id FROM mention WHERE scope_id = ?1
            AND memory_id IN (SELECT value FROM json_each(?2))"
    };
}

/// Those, and every entity one of them has absorbed: a mention of an absorbed
/// entity is recorded on its survivor, and stays there when the merge is
/// reversed.
macro_rules! affected {
    () => {
        concat!(
            touched!(),
            " UNION SELECT absorbed FROM entity_merge WHERE scope_id = ?1 AND survivor IN (",
            touched!(),
            ")"
        )
    };
}

/// The entity of the alias `a`, and every survivor that has absorbed it.
macro_rules! bearers {
    () => {
        "(SELECT a.entity_id UNION ALL
          SELECT survivor FROM entity_merge WHERE scope_id = ?1 AND absorbed = a.entity_id)"
    };
}

/// The mentions that state the alias `a`, by memories that are neither erased
/// nor in `?2`. A mention keeps a byte range, so what it says is read from the
/// memory: the name itself, or a wiki link around it (031 B-5). A record that
/// is not JSON states nothing, and cannot stop an erasure.
///
/// This runs where every write waits. The join order is fixed, because the
/// planner has no statistics and can choose to read the scope once per alias.
/// A range that cannot state the name is passed over before its memory is
/// read: one too short, and a longer one unless the entity, or one merged with
/// it, is a concept. Only a concept is named by a link. The `+` keeps that
/// check on the entity's id, not on an index over every concept of the scope.
macro_rules! stating {
    () => {
        stating!("AND x.memory_id NOT IN (SELECT value FROM json_each(?2))")
    };
    ($remaining:literal) => {
        concat!(
            "FROM (SELECT EXISTS (SELECT 1 FROM entity c
                WHERE +c.scope_id = ?1 AND +c.kind = 'concept' AND c.entity_id IN (
                    SELECT entity_id FROM entity WHERE +scope_id = ?1 AND entity_id IN ",
            bearers!(),
            " UNION ALL SELECT absorbed FROM entity_merge WHERE scope_id = ?1 AND survivor IN ",
            bearers!(),
            ")) AS linked) k
             CROSS JOIN mention x INDEXED BY mention_entity CROSS JOIN memory m
             WHERE x.scope_id = ?1 AND x.entity_id IN ",
            bearers!(),
            " AND (x.byte_end - x.byte_start = length(CAST(a.alias AS BLOB))
                OR (k.linked AND x.byte_end - x.byte_start > length(CAST(a.alias AS BLOB))))
              ",
            $remaining,
            "
              AND m.scope_id = x.scope_id AND m.id = x.memory_id AND m.status <> 'erased'
              AND CASE WHEN json_valid(m.record) THEN (
                SELECT said = CAST(a.alias AS BLOB) OR (substr(said, 1, 2) = CAST('[[' AS BLOB)
                    AND instr(said, CAST(a.alias AS BLOB)) > 0)
                FROM (SELECT substr(CAST(json_extract(m.record, '$.body.text') AS BLOB),
                    x.byte_start + 1, x.byte_end - x.byte_start) AS said)) ELSE 0 END"
        )
    };
}

/// Only a name that the text of a memory in `?2` holds: another one is not
/// this erasure's to remove, whoever wrote it.
const FORGET_ALIASES_SQL: &str = concat!(
    "DELETE FROM entity_alias AS a WHERE a.scope_id = ?1 AND a.entity_id IN (",
    affected!(),
    ") AND EXISTS (SELECT 1 FROM mention y INDEXED BY mention_entity CROSS JOIN memory g
        WHERE y.scope_id = ?1 AND y.entity_id IN ",
    bearers!(),
    " AND y.memory_id IN (SELECT value FROM json_each(?2))
          AND g.scope_id = y.scope_id AND g.id = y.memory_id
          AND CASE WHEN json_valid(g.record) THEN
            instr(CAST(json_extract(g.record, '$.body.text') AS BLOB),
                CAST(a.alias AS BLOB)) > 0 ELSE 1 END)
      AND NOT EXISTS (SELECT 1 ",
    stating!(),
    ")"
);

/// The alias most memories state, counted to a hundred, then the first in byte
/// order.
const RENAME_SQL: &str = concat!(
    "UPDATE entity SET canonical = COALESCE((
        SELECT a.alias FROM entity_alias a
        WHERE a.scope_id = ?1 AND a.entity_id = entity.entity_id
        ORDER BY (SELECT COUNT(*) FROM (SELECT DISTINCT x.memory_id ",
    stating!(),
    " LIMIT 100)) DESC, a.alias LIMIT 1), '')
     WHERE scope_id = ?1 AND entity_id IN (",
    affected!(),
    ") AND NOT EXISTS (SELECT 1 FROM entity_alias k WHERE k.scope_id = ?1
            AND k.entity_id = entity.entity_id AND k.alias = entity.canonical)"
);

/// What follows is for a scope held to the rules in force (014 B-12), where a
/// name goes when no remaining memory states it (B-11). `?2` is a list of
/// entities. The names no memory states, by entity:
pub(crate) const UNSTATED_ALIASES_SQL: &str = concat!(
    "SELECT a.rowid AS k, a.entity_id AS id FROM entity_alias a
     WHERE a.scope_id = ?1 AND NOT EXISTS (SELECT 1 ",
    stating!(""),
    ")"
);

pub(crate) const REMOVE_UNSTATED_SQL: &str = concat!(
    "DELETE FROM entity_alias AS a WHERE a.scope_id = ?1
       AND a.entity_id IN (SELECT value FROM json_each(?2))
       AND NOT EXISTS (SELECT 1 ",
    stating!(""),
    ")"
);

/// The entities shown under a name that is not one of theirs.
pub(crate) const MISNAMED_SQL: &str = "SELECT e.entity_id AS k, e.entity_id AS id FROM entity e
    WHERE e.scope_id = ?1 AND e.canonical <> '' AND NOT EXISTS (
        SELECT 1 FROM entity_alias k WHERE k.scope_id = ?1
            AND k.entity_id = e.entity_id AND k.alias = e.canonical)";

/// Name them as [`RENAME_SQL`] does.
pub(crate) const RENAME_LISTED_SQL: &str = concat!(
    "UPDATE entity SET canonical = COALESCE((
        SELECT a.alias FROM entity_alias a
        WHERE a.scope_id = ?1 AND a.entity_id = entity.entity_id
        ORDER BY (SELECT COUNT(*) FROM (SELECT DISTINCT x.memory_id ",
    stating!(""),
    " LIMIT 100)) DESC, a.alias LIMIT 1), '')
     WHERE scope_id = ?1 AND canonical <> ''
        AND entity_id IN (SELECT value FROM json_each(?2))
        AND NOT EXISTS (SELECT 1 FROM entity_alias k WHERE k.scope_id = ?1
            AND k.entity_id = entity.entity_id AND k.alias = entity.canonical)"
);

const FORGET_VECTORS_SQL: &str = concat!(
    "UPDATE entity SET vector_model = NULL, vector_revision = NULL, vector_dims = NULL,
        vector_normalized = NULL, vector = NULL
     WHERE scope_id = ?1 AND vector IS NOT NULL AND entity_id IN (",
    touched!(),
    ")"
);

/// Before the sweep of the memories in `memories`, a JSON list of ids: remove
/// the names only they state, and the vectors of the entities they mention
/// (017 B-11). It reads their mentions, so it precedes the sweep.
pub fn stage_forget_names(txn: &mut TxnBuilder, scope_id: &str, memories: &str) {
    for sql in [FORGET_ALIASES_SQL, RENAME_SQL, FORGET_VECTORS_SQL] {
        txn.push(Statement::with_params(
            sql,
            vec![Value::from(scope_id), Value::from(memories)],
        ));
    }
}

/// A name an entity has, and the name the entity is shown under.
#[derive(Clone, Debug, Deserialize)]
pub struct HeldName {
    /// The entity.
    pub entity_id: String,
    /// The name it is shown under.
    pub canonical: String,
    /// One of its names.
    pub alias: String,
    /// The same name, normalized.
    pub normalized: String,
}

const HELD_NAMES_SQL: &str = concat!(
    "SELECT e.entity_id AS entity_id, e.canonical AS canonical, a.alias AS alias,
        a.normalized AS normalized
     FROM entity e JOIN entity_alias a ON a.scope_id = e.scope_id AND a.entity_id = e.entity_id
     WHERE e.scope_id = ?1 AND e.entity_id IN (",
    affected!(),
    ") ORDER BY e.entity_id, a.alias"
);

/// The names [`stage_forget_names`] can reach, read before it runs, so that a
/// memory that is read again can keep those it still states (017 D-19).
///
/// # Errors
///
/// The store's error.
pub async fn held_names(
    store: &StoreHandle,
    scope_id: &str,
    memories: &str,
) -> Result<Vec<HeldName>, Error> {
    let params = vec![Value::from(scope_id), Value::from(memories)];
    store.query_consistent(HELD_NAMES_SQL, params).await
}

/// Give a name back to the entity that had it, when that is `entity` or one it
/// has absorbed. The caller stages it for a name that a mention of `entity`
/// states, and before it adds that name to `entity` itself.
pub fn stage_held_name(txn: &mut TxnBuilder, scope_id: &str, held: &HeldName, entity: &str) {
    txn.push(Statement::with_params(
        "INSERT INTO entity_alias (scope_id, entity_id, alias, normalized)
         SELECT ?1, entity_id, ?3, ?4 FROM entity
         WHERE scope_id = ?1 AND entity_id = ?2 AND (entity_id = ?5 OR merged_into = ?5)
         ON CONFLICT DO NOTHING",
        vec![
            Value::from(scope_id),
            Value::from(held.entity_id.as_str()),
            Value::from(held.alias.as_str()),
            Value::from(held.normalized.as_str()),
            Value::from(entity),
        ],
    ));
}

/// Show an entity under the name it had, if it still has that name.
pub fn stage_held_canonical(txn: &mut TxnBuilder, scope_id: &str, held: &HeldName) {
    txn.push(Statement::with_params(
        "UPDATE entity SET canonical = ?3
         WHERE scope_id = ?1 AND entity_id = ?2 AND canonical <> ?3 AND EXISTS (
            SELECT 1 FROM entity_alias a
            WHERE a.scope_id = ?1 AND a.entity_id = ?2 AND a.alias = ?3)",
        vec![
            Value::from(scope_id),
            Value::from(held.entity_id.as_str()),
            Value::from(held.canonical.as_str()),
        ],
    ));
}

/// After a sweep: mark every edge left without a source `origin_erased`, and
/// remove its literal (017 B-11).
///
/// An edge always has at least one source while it is `active` or
/// `superseded`, so an edge with none lost its last one to erasure. The edge
/// row is kept: neither side of a contradiction is ever deleted (017 FR-005).
/// Its literal becomes empty, not NULL, since an edge has one object.
pub fn stage_origin_erased(txn: &mut TxnBuilder, scope_id: &str) {
    txn.push(Statement::with_params(
        "UPDATE edge SET status = 'origin_erased',
             object_literal = CASE WHEN object_literal IS NOT NULL THEN '' END
         WHERE scope_id = ?1 AND status <> 'origin_erased'
           AND NOT EXISTS (
             SELECT 1 FROM edge_source
             WHERE edge_source.scope_id = ?1 AND edge_source.edge_id = edge.edge_id
           )",
        vec![Value::from(scope_id)],
    ));
}

/// Remove every graph row of a scope (scope erasure, 014 B-8).
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    for table in [
        "mention",
        "edge_source",
        "extraction",
        "contradiction",
        "edge",
        "entity_merge",
        "entity_alias",
        "entity",
    ] {
        txn.push(Statement::with_params(
            format!("DELETE FROM {table} WHERE scope_id = ?1"),
            vec![Value::from(scope_id)],
        ));
    }
}

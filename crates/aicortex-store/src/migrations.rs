//! The schema, as an ordered list of rahi migrations (spec 012 B-1, B-2).
//!
//! The predecessor had no migrations at all: its schema was SQL pasted from a
//! document, so every deployment was a different shape and every later
//! extension had to guess the prior state (`openbrain://no-schema-management`).
//! Here the schema is a list of versioned values the chassis applies through
//! its `migrate` verb, and `serve` refuses to start behind it
//! (`rahi://030`). A migration that has shipped is never edited: a mistake is
//! a new migration with the next version.
//!
//! Every later spec that owns a table appends to [`migrations`] with an
//! `extends` edge on this file and a version above the last one here. A new table that
//! holds what belongs to a scope is tied to that scope by the schema itself, with a
//! foreign key that cascades, and not only by the code that erases (spec 045 D-40).

use rahi_store::Migration;

/// The chassis's own coordination tables: the lease fence and the outbox.
///
/// The outbox is not an optional extra here. Spec 012 B-4 commits a memory
/// and the work its capture implies in one transaction, and the only way a
/// notify becomes durable with the row it describes is
/// [`rahi_store::Outbox::stage`], which needs this table
/// (`rahi_store::coordination_migration`). An app that stages an envelope
/// carries this migration, so this one does.
pub const COORDINATION_VERSION: u32 = 1;

/// The memory schema of B-2: the five tables and their three indexes.
///
/// Distinct from `aicortex_types::MEMORY_SCHEMA_VERSION`, which versions the
/// shape of one record; this versions the shape of the database.
pub const MEMORY_TABLES_VERSION: u32 = 2;

/// The digest-key table of spec 013 B-9, appended by that spec under an
/// `extends` edge on this file.
///
/// Its own migration rather than a column on an existing table: the keys are
/// a different object with a different lifetime from every memory row, and
/// erasure destroys them on their own terms (013 FR-007, 014 B-7, B-9).
pub const DECISION_KEY_VERSION: u32 = 3;

/// The predicate registry of spec 050 B-15, appended by that spec under an
/// `extends` edge on this file.
pub const PREDICATE_REGISTRY_VERSION: u32 = 4;

/// Claim proposals, admission records and admission policies of spec 051,
/// appended by that spec under an `extends` edge on this file.
pub const CLAIM_ADMISSION_VERSION: u32 = 5;

/// The lifecycle columns and tables of spec 014, appended by that spec under
/// an `extends` edge on this file.
///
/// Three kinds of thing, and none of them touches what a memory *says*: the
/// columns a lifecycle predicate needs on the memory row (012 D-3's rule for
/// why a column exists at all), the per-capture source log a merge appends to
/// (014 B-2), and the journal a resumable scope erasure writes its progress
/// to (014 B-9).
pub const LIFECYCLE_VERSION: u32 = 6;

/// Durable erasure accounting and resumable fingerprint progress (spec 014).
pub const ERASURE_RECEIPTS_VERSION: u32 = 7;

/// Append-only bitemporal claim history and its per-scope transaction counter.
pub const CLAIM_HISTORY_VERSION: u32 = 8;

/// The non-additive embedding schema version introduced by spec 015.
pub const EMBEDDING_MIGRATION_VERSION: u32 = 9;

/// The version an up-to-date store records, which is the highest below.
///
/// `aicortex migrate` reports reaching it (AC-2), and `aicortex serve`
/// refuses with the chassis's stale exit code against a store below it.
pub const EXPECTED_SCHEMA_VERSION: u32 = crate::coordination_tables::HISTORY_VERSION;

/// Who made each capture, on its row of the source log (spec 014 D-32).
pub const SOURCE_ACTOR_VERSION: u32 = crate::claims_repo::VERSION + 1;

/// Durable Decision delivery, additive for binaries that never read it.
pub const DECISION_OUTBOX_VERSION: u32 = crate::ingest_tables::INGEST_EXPIRED_VERSION + 1;

/// The conversation reference of spec 031 B-9 on the provenance row, added by
/// spec 025 section 2 because evidence delivery is built first: two nullable
/// columns and the index `conversation_turns` reads through (031 B-11).
pub const CONVERSATION_VERSION: u32 = GRAPH_VERSION + 1;

/// The curation schema of spec 034, appended by that spec under an `extends`
/// edge on this file; its tables live in [`crate::curation_tables`].
pub use crate::curation_tables::CURATION_VERSION;
/// The decision references of spec 024, appended by that spec under an
/// `extends` edge on this file; its table lives in [`crate::decision_ref`].
pub use crate::decision_ref::DECISION_REF_VERSION;
/// The graph schema of spec 017, appended by that spec under an `extends`
/// edge on this file; its tables live in [`crate::graph_tables`].
pub use crate::graph_tables::GRAPH_VERSION;
/// The source adapter schema of spec 030, appended by that spec under an
/// `extends` edge on this file; its tables live in [`crate::ingest_tables`].
pub use crate::ingest_tables::INGEST_VERSION;
/// The persisted recall trace of spec 018 B-6, appended by that spec under an
/// `extends` edge on this file; its table lives in [`crate::recall_trace_table`].
pub use crate::recall_trace_table::RECALL_TRACE_VERSION;
/// The review queue and promotion schema of spec 023, appended by that spec
/// under an `extends` edge on this file; its tables live in
/// [`crate::review_tables`].
pub use crate::review_tables::REVIEW_VERSION;
/// The text index of spec 016 B-5, appended by that spec under an `extends`
/// edge on this file; its tables live in [`crate::text_postings`].
pub use crate::text_postings::TEXT_INDEX_VERSION;

/// The conversation reference as columns of the provenance row (031 B-9).
///
/// Both are null for a memory that is not a turn of a conversation. The
/// index is partial, so it holds only message memories and costs nothing for
/// the rest; its key order is the scope, the source system, the conversation
/// id, and the turn, which is the order 031 B-11's read selects and sorts by.
const CONVERSATION_COLUMNS: &str = "ALTER TABLE provenance ADD COLUMN conversation_id TEXT;
ALTER TABLE provenance ADD COLUMN conversation_turn INTEGER;
CREATE INDEX provenance_conversation
    ON provenance (scope_id, source_system, conversation_id, conversation_turn)
    WHERE conversation_id IS NOT NULL";

const CLAIM_HISTORY_TABLES: &str = "CREATE TABLE claim_tx_counter (
    scope_id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL
);
CREATE TABLE claim_history (
    claim_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    subject_namespace TEXT NOT NULL,
    subject_kind TEXT NOT NULL,
    subject_key TEXT NOT NULL,
    predicate_namespace TEXT NOT NULL,
    predicate_name TEXT NOT NULL,
    predicate_version INTEGER NOT NULL,
    slot_key TEXT,
    tx_seq INTEGER NOT NULL,
    recorded_at INTEGER NOT NULL,
    valid_time TEXT NOT NULL,
    source_time TEXT,
    source_seq INTEGER,
    authority TEXT NOT NULL,
    sourcing TEXT NOT NULL,
    admission TEXT NOT NULL,
    supersession TEXT NOT NULL,
    hostile_content INTEGER NOT NULL,
    origin_erased INTEGER NOT NULL DEFAULT 0,
    erased INTEGER NOT NULL DEFAULT 0,
    claim TEXT
);
CREATE UNIQUE INDEX claim_history_scope_tx ON claim_history (scope_id, tx_seq);
CREATE INDEX claim_history_subject_tx ON claim_history
    (scope_id, subject_namespace, subject_kind, subject_key, tx_seq);
CREATE TABLE claim_relation (
    scope_id TEXT NOT NULL,
    from_claim_id TEXT NOT NULL,
    relation_kind TEXT NOT NULL,
    to_kind TEXT NOT NULL,
    to_id TEXT NOT NULL,
    tx_seq INTEGER NOT NULL,
    recorded_at INTEGER NOT NULL,
    authority TEXT NOT NULL,
    document TEXT,
    PRIMARY KEY (scope_id, from_claim_id, relation_kind, to_kind, to_id)
);
CREATE TABLE claim_retraction (
    scope_id TEXT NOT NULL,
    target_claim_id TEXT NOT NULL,
    tx_seq INTEGER NOT NULL,
    recorded_at INTEGER NOT NULL,
    document TEXT NOT NULL,
    PRIMARY KEY (scope_id, target_claim_id, tx_seq)
);
CREATE TABLE claim_source (
    scope_id TEXT NOT NULL,
    claim_id TEXT NOT NULL,
    source_memory_id TEXT NOT NULL,
    PRIMARY KEY (scope_id, claim_id, source_memory_id)
);";

const EMBEDDING_TABLES: &str = "CREATE TABLE embedding_model (
    model_id TEXT NOT NULL,
    revision INTEGER PRIMARY KEY,
    dims INTEGER NOT NULL,
    normalized INTEGER NOT NULL,
    first_seen INTEGER NOT NULL,
    active INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX embedding_model_one_active
    ON embedding_model (active) WHERE active = 1;
CREATE TABLE chunk (
    chunk_id TEXT NOT NULL UNIQUE,
    scope_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    model_revision INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    byte_start INTEGER NOT NULL,
    byte_end INTEGER NOT NULL,
    PRIMARY KEY (scope_id, memory_id, model_revision, ordinal),
    FOREIGN KEY (model_revision) REFERENCES embedding_model (revision)
);
CREATE TABLE embedding (
    scope_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    model_revision INTEGER NOT NULL,
    chunk_ordinal INTEGER NOT NULL,
    dims INTEGER NOT NULL,
    normalized INTEGER NOT NULL,
    vector BLOB NOT NULL,
    updated INTEGER NOT NULL,
    CHECK (length(vector) = dims * 4),
    PRIMARY KEY (scope_id, memory_id, model_revision, chunk_ordinal),
    FOREIGN KEY (model_revision) REFERENCES embedding_model (revision),
    FOREIGN KEY (scope_id, memory_id, model_revision, chunk_ordinal)
        REFERENCES chunk (scope_id, memory_id, model_revision, ordinal)
);
CREATE INDEX IF NOT EXISTS embedding_scope_revision_memory
    ON embedding (scope_id, model_revision, memory_id)";

/// The scope a memory lives in (B-2).
///
/// `scope_id` is the digest [`crate::ScopeId`] derives from the owner, the
/// kind and the key, so a writer computes it without a read and two replicas
/// agree on it without coordinating. The natural key is unique as well, so a
/// second row for the same scope is a constraint violation rather than a
/// duplicate: `key` is the empty string, never `NULL`, because SQLite treats
/// two `NULL`s in a unique index as distinct and would admit both.
const SCOPE_TABLE: &str = "CREATE TABLE IF NOT EXISTS scope (
    scope_id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    created INTEGER NOT NULL,
    UNIQUE (owner, kind, key)
)";

/// The record of 011, one row, body inline (B-2, D-1, D-3).
///
/// `record` is the memory's own serde JSON and is the single source of truth
/// for what the memory says. Every other column is a projection of it,
/// written by the same function in the same statement, so the two cannot
/// disagree: they exist because a predicate, an index, or a counter needs the
/// value in a column rather than inside a document (D-3).
const MEMORY_TABLE: &str = "CREATE TABLE IF NOT EXISTS memory (
    id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL REFERENCES scope (scope_id),
    status TEXT NOT NULL,
    superseded_by TEXT,
    kind TEXT NOT NULL,
    trust TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    body_bytes INTEGER NOT NULL,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL,
    record TEXT NOT NULL
)";

/// Where a claim came from (B-2).
///
/// One row per memory, carrying its own `scope_id` so that a provenance read
/// states the scope in its own predicate rather than reaching the memory
/// table for it (B-3, B-9).
const PROVENANCE_TABLE: &str = "CREATE TABLE IF NOT EXISTS provenance (
    memory_id TEXT PRIMARY KEY REFERENCES memory (id),
    scope_id TEXT NOT NULL,
    source_system TEXT NOT NULL,
    source_external_id TEXT,
    source_locator TEXT,
    captured_at INTEGER NOT NULL,
    ingested_at INTEGER NOT NULL,
    extractor_name TEXT,
    extractor_version TEXT
)";

/// `derived_from` as a child table (B-2).
///
/// `position` preserves the order the parents were named in, so a record
/// round-trips through the store unchanged. `scope_id` is the child's, for
/// the same reason the provenance row carries one: a derivation is read under
/// a scope predicate, and a parent in another scope is not reachable through
/// it (B-9).
const DERIVATION_TABLE: &str = "CREATE TABLE IF NOT EXISTS memory_derivation (
    memory_id TEXT NOT NULL REFERENCES memory (id),
    parent_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    scope_id TEXT NOT NULL,
    PRIMARY KEY (memory_id, parent_id)
)";

/// The aggregates, maintained rather than computed (B-6).
///
/// The predecessor's statistics endpoint read every row's metadata into
/// memory to count things (`openbrain://stats-loads-everything`). This table
/// is the answer: one row per scope, kind and status, updated in the same
/// transaction as the row that changes it, so `stats` is a bounded read
/// whose cost does not grow with the number of memories.
const COUNTER_TABLE: &str = "CREATE TABLE IF NOT EXISTS scope_counter (
    scope_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (scope_id, kind, status)
)";

/// The listing index: the keyset order of B-7, inside one scope.
const LISTING_INDEX: &str = "CREATE INDEX IF NOT EXISTS memory_scope_status_created
    ON memory (scope_id, status, created DESC)";

/// Uniqueness among the memories that still exist (B-2).
///
/// Partial, because an erased memory's fingerprint must not keep a new
/// capture of the same content out: erasure is real (constitution XIV), and a
/// tombstone that reserved the content's identity would be a record of what
/// was forgotten.
const FINGERPRINT_INDEX: &str = "CREATE UNIQUE INDEX IF NOT EXISTS memory_scope_fingerprint
    ON memory (scope_id, fingerprint) WHERE status <> 'erased'";

/// The curators' index (B-2): what changed, by state, across scopes.
///
/// The one index that does not lead with `scope_id`, because the workers of
/// spec 034 sweep by state. It is an index, not a licence: a read still names
/// its scope in the predicate (B-3).
const CURATOR_INDEX: &str = "CREATE INDEX IF NOT EXISTS memory_status_updated
    ON memory (status, updated)";

/// One Decision's digest key (spec 013 B-9).
///
/// `secret` is the HMAC key and `algorithm` is the identifier stamped beside
/// the digest, so a later construction can be told from this one rather than
/// having to be guessed. `memory_id` is present exactly when the Decision
/// covers a stored row, which is how the erasure of a quarantined memory
/// finds the key to destroy; a refusal stores no row and its key is reachable
/// through the scope alone.
const DECISION_KEY_TABLE: &str = "CREATE TABLE IF NOT EXISTS decision_key (
    key_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    memory_id TEXT,
    algorithm TEXT NOT NULL,
    secret BLOB NOT NULL,
    created INTEGER NOT NULL
)";

/// Erasure's index: every key of a scope, and every key of a memory.
///
/// Leading with `scope_id` for the same reason every other index here does: a
/// destruction names its scope in the predicate, and the index that serves it
/// must not invite a statement that does not (spec 012 B-3).
const DECISION_KEY_INDEX: &str = "CREATE INDEX IF NOT EXISTS decision_key_scope_memory
    ON decision_key (scope_id, memory_id)";

/// One registered version of one namespace's vocabulary (spec 050 B-15).
///
/// Not scoped: a vocabulary is shared by every scope that writes claims in
/// its namespace, and it is not memory content. `document` is the set's own
/// serde JSON and `digest` is what the registration's Decision names. The
/// primary key makes a version immutable at the table as well as in the
/// rule: a second insert of one version fails the transaction.
const PREDICATE_REGISTRY_TABLE: &str = "CREATE TABLE IF NOT EXISTS predicate_registry (
    namespace TEXT NOT NULL,
    version INTEGER NOT NULL,
    digest TEXT NOT NULL,
    document TEXT NOT NULL,
    registered_by TEXT NOT NULL,
    registered_at INTEGER NOT NULL,
    PRIMARY KEY (namespace, version)
)";

/// One claim proposal (spec 051 B-2): append-only, never read by a
/// projection. `document` is the proposal's serde JSON, evidence included.
const CLAIM_PROPOSAL_TABLE: &str = "CREATE TABLE IF NOT EXISTS claim_proposal (
    proposal_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    claim_id TEXT NOT NULL,
    predicate TEXT NOT NULL,
    proposer TEXT NOT NULL,
    proposed_at INTEGER NOT NULL,
    document TEXT NOT NULL
)";

/// The proposals of one claim in one scope.
const CLAIM_PROPOSAL_INDEX: &str = "CREATE INDEX IF NOT EXISTS claim_proposal_scope_claim
    ON claim_proposal (scope_id, claim_id)";

/// One admission (spec 051 B-11): written in the transaction that appends
/// the claim, naming the policy version it was judged under and the
/// evidence it was judged on.
const CLAIM_ADMISSION_TABLE: &str = "CREATE TABLE IF NOT EXISTS claim_admission (
    claim_id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    proposal_id TEXT NOT NULL,
    policy_id TEXT NOT NULL,
    policy_version INTEGER NOT NULL,
    authority TEXT NOT NULL,
    sourcing TEXT NOT NULL,
    verdict TEXT NOT NULL,
    evidence TEXT NOT NULL,
    relations TEXT NOT NULL,
    corrects TEXT NOT NULL,
    conflicts TEXT NOT NULL,
    admitted_at INTEGER NOT NULL
)";

/// The admission of one proposal in one scope.
const CLAIM_ADMISSION_INDEX: &str = "CREATE INDEX IF NOT EXISTS claim_admission_scope_proposal
    ON claim_admission (scope_id, proposal_id)";

/// One version of one admission policy (spec 051 B-12). Not scoped: a policy
/// is deployment configuration, not memory content. The primary key makes a
/// version immutable.
const ADMISSION_POLICY_TABLE: &str = "CREATE TABLE IF NOT EXISTS admission_policy (
    policy_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    digest TEXT NOT NULL,
    document TEXT NOT NULL,
    registered_by TEXT NOT NULL,
    registered_at INTEGER NOT NULL,
    PRIMARY KEY (policy_id, version)
)";

/// When a memory stops being true (spec 014 B-5).
///
/// A column rather than a field of the record, because the record of 011 has
/// no `valid_until` and 014 may not amend another spec's type to get one
/// (014 D-3). It is read by a predicate and by nothing else, which is exactly
/// the test 012 D-3 sets for a column existing at all.
const MEMORY_VALID_UNTIL: &str = "ALTER TABLE memory ADD COLUMN valid_until INTEGER";

/// Whether this memory's origin has been erased (spec 014 B-8).
///
/// Erasing a memory does not erase what was derived from it, because a
/// derived summary may be independently valuable; it marks the derivative so
/// that a recall trace can say the citation's origin is gone rather than
/// present a derived claim as if its source were still standing.
const MEMORY_ORIGIN_ERASED: &str =
    "ALTER TABLE memory ADD COLUMN origin_erased INTEGER NOT NULL DEFAULT 0";

/// The fencing token of the lease that last wrote the row.
///
/// Required by [`rahi_store::StoreHandle::fenced_txn`], which is how spec 014
/// B-5's expiry pass runs: a superseded lease holder's statements match no
/// row rather than racing the holder that replaced it. `0` is the value a row
/// written outside any lease carries, and it is below every minted token, so
/// an ordinary capture is never fenced out of its own row.
const MEMORY_FENCE: &str = "ALTER TABLE memory ADD COLUMN fence INTEGER NOT NULL DEFAULT 0";

/// The same column on the counters, for the same reason.
///
/// A leased pass that moved a memory between states without moving the
/// counter in the same transaction would leave `stats` wrong until somebody
/// recounted, and recounting is the scan this schema exists to avoid (B-6).
const COUNTER_FENCE: &str = "ALTER TABLE scope_counter ADD COLUMN fence INTEGER NOT NULL DEFAULT 0";

/// The expiry sweep's index (spec 014 B-5).
///
/// Leads with `status` so the sweep reads only the memories that could
/// expire, and carries `valid_until` so the due ones are a range scan rather
/// than a filter over all of them.
const EXPIRY_INDEX: &str = "CREATE INDEX IF NOT EXISTS memory_status_valid_until
    ON memory (status, valid_until)";

/// One row per *capture*, as opposed to one row per memory (spec 014 B-2).
///
/// 012 B-2 keeps `provenance` at one row per memory, and that stays true:
/// that row is the projection of the provenance the record carries. This
/// table is the other question, which a merge makes askable for the first
/// time: a repeated capture does not insert a second memory, so without this
/// the second capture's source would simply be lost. `ordinal` is `0` for the
/// capture that created the row and rises with each merge, so the order the
/// sources arrived in survives.
const SOURCE_TABLE: &str = "CREATE TABLE IF NOT EXISTS memory_source (
    memory_id TEXT NOT NULL REFERENCES memory (id),
    ordinal INTEGER NOT NULL,
    scope_id TEXT NOT NULL,
    source_system TEXT NOT NULL,
    source_external_id TEXT,
    source_locator TEXT,
    captured_at INTEGER NOT NULL,
    ingested_at INTEGER NOT NULL,
    extractor_name TEXT,
    extractor_version TEXT,
    PRIMARY KEY (memory_id, ordinal)
)";

/// The source log's index: every source of one memory, under its scope.
const SOURCE_INDEX: &str = "CREATE INDEX IF NOT EXISTS memory_source_scope_memory
    ON memory_source (scope_id, memory_id)";

/// What a scope erasure has done so far (spec 014 B-9).
///
/// A scope erasure runs in bounded batches under a lease and must survive the
/// process that started it. Resumption itself needs no state, because the
/// work is defined by what is left rather than by a cursor: the next batch is
/// the next memories in the scope that are not erased yet, so a crash loses
/// at most the batch that was in flight and a rerun is idempotent. What the
/// journal adds is the per-batch progress B-9 requires to be reportable, and
/// the batch number the single completion Decision counts. Version 7 adds
/// operation identity and key counts; all progress then commits atomically
/// with the destructive statements.
const ERASURE_JOURNAL_TABLE: &str = "CREATE TABLE IF NOT EXISTS erasure_journal (
    scope_id TEXT NOT NULL,
    batch INTEGER NOT NULL,
    memories INTEGER NOT NULL,
    derivatives INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (scope_id, batch)
)";

/// Spec 015's embedding schema migration.
///
/// It is constructed here to preserve the downward-only crate dependency
/// graph while spec 015 extends this list.
#[must_use]
pub fn embedding_migration() -> Migration {
    Migration::new(
        EMBEDDING_MIGRATION_VERSION,
        "embedding models, chunks, and vectors",
        EMBEDDING_TABLES,
    )
}

/// The migrations, in version order (B-1).
///
/// The chassis records each applied version and applies only later versions
/// on a subsequent run. Individual migrations need not be independently
/// idempotent; their additive declarations describe compatibility while
/// crossing a version, not whether their SQL can execute twice.
///
/// This list retains the standalone cell's `app` history. Library hosts use
/// [`crate::migration_set`], whose declared requirements make the Rahi
/// coordination and receipt sets mandatory before any Aicortex migration is
/// applied.
#[must_use]
pub fn migrations() -> &'static [Migration] {
    LIST.as_slice()
}

static LIST: std::sync::LazyLock<[Migration; 43]> = std::sync::LazyLock::new(|| {
    [
        // Creation-only migrations are additive (spec 046 B-2, D-2). Versions
        // 7 and 9 below are deliberately not additive. The declaration is not
        // part of the SQL, so it does not change the recorded checksum (046
        // B-3).
        rahi_store::coordination_migration(COORDINATION_VERSION).additive(),
        Migration::new(
            MEMORY_TABLES_VERSION,
            "aicortex memory schema",
            [
                SCOPE_TABLE,
                MEMORY_TABLE,
                PROVENANCE_TABLE,
                DERIVATION_TABLE,
                COUNTER_TABLE,
                LISTING_INDEX,
                FINGERPRINT_INDEX,
                CURATOR_INDEX,
            ]
            .join(";\n"),
        )
        .additive(),
        Migration::new(
            DECISION_KEY_VERSION,
            "aicortex decision digest keys",
            [DECISION_KEY_TABLE, DECISION_KEY_INDEX].join(";\n"),
        )
        .additive(),
        Migration::new(
            PREDICATE_REGISTRY_VERSION,
            "aicortex predicate registry",
            PREDICATE_REGISTRY_TABLE,
        )
        .additive(),
        Migration::new(
            CLAIM_ADMISSION_VERSION,
            "aicortex claim admission",
            [
                CLAIM_PROPOSAL_TABLE,
                CLAIM_PROPOSAL_INDEX,
                CLAIM_ADMISSION_TABLE,
                CLAIM_ADMISSION_INDEX,
                ADMISSION_POLICY_TABLE,
            ]
            .join(";\n"),
        )
        .additive(),
        // `ALTER TABLE` has no `IF NOT EXISTS` in SQLite, so unlike the
        // migrations above this one is not idempotent on its own. It does not
        // need to be: the chassis reads `schema_version` and applies only the
        // versions above what the store records (`rahi_store::migrate`), so a
        // rerun against a store that already carries version 6 applies
        // nothing at all.
        //
        // Additive under rahi 036 B-8 (spec 046 B-2): it adds nullable or
        // defaulted columns, an index and two tables, and an older binary
        // reads and writes the memory row without them (014 D-14).
        Migration::new(
            LIFECYCLE_VERSION,
            "aicortex lifecycle columns, source log and erasure journal",
            [
                MEMORY_VALID_UNTIL,
                MEMORY_ORIGIN_ERASED,
                MEMORY_FENCE,
                COUNTER_FENCE,
                EXPIRY_INDEX,
                SOURCE_TABLE,
                SOURCE_INDEX,
                ERASURE_JOURNAL_TABLE,
            ]
            .join(";\n"),
        )
        .additive(),
        // Not declared additive (spec 046 B-2): it carries the fingerprint
        // version the re-digest of 014 B-1 advances, and an older binary
        // would keep minting the old digest beside rows that carry the new
        // one (014 D-14).
        Migration::new(
            ERASURE_RECEIPTS_VERSION,
            "aicortex durable erasure receipts and fingerprint progress",
            "CREATE TABLE erasure_receipt (
                scope_id TEXT NOT NULL,
                target TEXT NOT NULL,
                decision_id TEXT NOT NULL UNIQUE,
                decision TEXT NOT NULL,
                ready INTEGER NOT NULL DEFAULT 0,
                delivered INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (scope_id, target)
            );
            ALTER TABLE erasure_journal ADD COLUMN operation TEXT NOT NULL DEFAULT 'legacy';
            ALTER TABLE erasure_journal ADD COLUMN keys_destroyed INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE erasure_journal ADD COLUMN marked INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE memory ADD COLUMN fingerprint_version INTEGER NOT NULL DEFAULT 0;
            CREATE INDEX memory_redigest ON memory (scope_id, fingerprint_version, id);",
        ),
        Migration::new(
            CLAIM_HISTORY_VERSION,
            "aicortex append-only bitemporal claim history",
            CLAIM_HISTORY_TABLES,
        )
        .additive(),
        // Not declared additive: an older binary does not know that erasure
        // must remove chunk, embedding, and embedding-queue rows. Allowing a
        // rollback across this version could retain derivatives of erased
        // content.
        embedding_migration(),
        // Not declared additive either: an older binary does not release
        // text postings on erasure (spec 016 B-5).
        crate::text_postings::text_index_migration(),
        // Not declared additive either: an older binary does not release
        // mentions and edge sources on erasure (spec 017 FR-006).
        crate::graph_tables::graph_migration(),
        // Additive: nullable columns and a partial index. An older binary
        // writes provenance rows without them and reads none of them.
        Migration::new(
            CONVERSATION_VERSION,
            "aicortex conversation reference on provenance",
            CONVERSATION_COLUMNS,
        )
        .additive(),
        // Not declared additive either: an older binary does not remove a
        // scope's traces when it erases the scope (spec 018 B-6).
        crate::recall_trace_table::recall_trace_migration(),
        // Additive: new tables only, and an older binary never reads them
        // (spec 023 D-3).
        crate::review_tables::review_migration(),
        // Additive: one new table that an older binary never reads (spec 024
        // D-1).
        crate::decision_ref::decision_ref_migration(),
        // Additive: new tables only, and an older binary never reads them
        // (spec 030 D-4).
        crate::ingest_tables::ingest_migration(),
        crate::ingest_tables::expired_migration(),
        Migration::new(
            DECISION_OUTBOX_VERSION,
            "aicortex decision outbox",
            "
            CREATE TABLE decision_outbox (
                scope_id TEXT NOT NULL,
                decision_id TEXT NOT NULL,
                decision TEXT NOT NULL,
                created INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                next_attempt INTEGER NOT NULL,
                last_error TEXT,
                state TEXT NOT NULL CHECK (state IN ('pending', 'appended', 'dead')),
                appended INTEGER,
                PRIMARY KEY (scope_id, decision_id)
            );
            CREATE INDEX decision_outbox_due ON decision_outbox (state, next_attempt);
        ",
        )
        .additive(),
        crate::gate_override_table::migration(),
        crate::webhook_tables::migration(),
        // Not declared additive: it adds review kinds an older binary cannot
        // read, and tables an older binary does not erase (spec 034 D-10).
        crate::curation_tables::curation_migration(),
        // Not declared additive: an older binary does not remove a scope's
        // credentials when it erases the scope (spec 065 B-6).
        crate::credential_repo::migration(),
        // Not declared additive: an older binary does not remove a scope's
        // spend rows when it erases the scope, and would not read the cap
        // (spec 049 B-4, D-8).
        crate::embedding_spend_table::migration(),
        // Not declared additive: an older binary does not remove what an
        // import mapped when it erases, nor mark it as erased (spec 042 D-21).
        crate::import_tables::migration(),
        // Not declared additive: an older binary would end or erase work and
        // leave its marker (spec 049 B-8, D-15).
        crate::embedding_pass_table::migration(),
        // Additive: an older binary neither writes nor reads the column, whose
        // default is zero (spec 017 D-13).
        crate::graph_tables::dropped_mentions_migration(),
        // Additive: an older binary leaves its markers without the column, and
        // an import then marks what it would refuse (spec 042 D-36).
        crate::import_tables::cascaded_migration(),
        // Not declared additive: an older binary would resolve and erase
        // without the list (spec 014 D-26).
        crate::review_tables::review_source_migration(),
        // Not declared additive: an older binary would erase a scope and leave
        // its rows (spec 034 D-25).
        crate::curation_tables::curation_position_migration(),
        // Not declared additive: an older binary refuses to read the new kinds
        // (spec 034 D-37).
        crate::curation_tables::review_kinds_migration(),
        // Not declared additive: an older binary would erase a scope and leave
        // its claims (spec 035 D-7).
        crate::claims_repo::migration(),
        // Additive: one nullable column. An older binary writes its rows without
        // it, and a row without it says that the actor is not known (spec 014
        // D-32).
        Migration::new(
            SOURCE_ACTOR_VERSION,
            "aicortex actor of each capture",
            "ALTER TABLE memory_source ADD COLUMN actor TEXT",
        )
        .additive(),
        // Not declared additive: an older binary would neither expire the notes
        // nor erase them (spec 035 D-10).
        crate::working_repo::migration(),
        // Not declared additive: an older binary would erase a scope and leave
        // its captured queries, and would not remove them in time (spec 040
        // D-28).
        crate::query_capture::migration(),
        // Additive: a column with a default, and a table whose rows go with
        // their trace whoever removes it (spec 018 D-13).
        crate::recall_trace_table::trace_memory_migration(),
        // Not declared additive: an older binary would erase a scope and leave
        // its coordination (spec 045 D-24).
        crate::coordination_tables::migration(),
        // Not declared additive: an older binary would erase a scope and leave
        // its cursors (spec 045 D-28).
        crate::coordination_tables::reading_migration(),
        // Additive: columns with defaults, in rows that an older binary erases
        // with the scope (spec 045 D-29).
        crate::coordination_tables::wakeup_migration(),
        // Not declared additive: an older binary would take a request without its
        // text for one that does not exist (spec 045 D-30).
        crate::coordination_tables::erasure_migration(),
        // Additive: an index (spec 045 D-37).
        crate::coordination_tables::report_migration(),
        // Not declared additive: it adds to what a deletion does (spec 045 D-40).
        crate::coordination_tables::finding_migration(),
        // Not declared additive: what stands depends on it (spec 045 D-42).
        crate::coordination_tables::settlement_migration(),
        // Not declared additive: an older binary would take imported history for what
        // was reported here (spec 045 D-45).
        crate::coordination_tables::history_migration(),
    ]
});

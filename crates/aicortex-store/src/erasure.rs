//! Forgetting, and proving it reached everything (spec 014 B-7 to B-9, B-11).
//!
//! Constitution XIII names a tension and this module is where it is resolved:
//! the decision chain is append-only and hash-linked, so anything written to
//! it is there forever, and a subject has a right to erasure. Both hold at
//! once provided content never enters the chain. What the chain records about
//! an erasure is that it happened, to which scope, on whose authority, and
//! how many derivative rows went; what it never records is the body, a hash
//! of the body, or anything a body could be guessed against.
//!
//! The last of those is the reason [`crate::DecisionKey`] exists. Spec 013
//! B-9 writes the digest of a refused or quarantined body into the chain
//! *keyed*, with the key in an application-store row, so destroying the row
//! leaves the chained digest an opaque value that cannot be confirmed against
//! a guess. B-11 is the other half of that bargain and is frozen on this
//! file: an erasure destroys the keys of every Decision about the erased
//! memory or scope, in the same transaction as the rest of the erasure.
//!
//! # What erasure reaches
//!
//! [`Eraser::erase`] removes, in one transaction: the body, every derivative
//! row this schema version carries, every derivation row naming the memory as
//! a child, its provenance detail, its per-capture source log, and its
//! Decision digest keys. What it leaves is a tombstone: the id, the scope,
//! the kind, the timestamps, and [`Status::Erased`]. A hard delete would
//! break referential integrity from derived memories and from recall traces
//! and produce a system that cannot explain why a citation is missing (D-1);
//! the tombstone carries no content, which is what the right actually
//! requires.
//!
//! # What erasure does not reach, and says so
//!
//! Erasing a memory does not erase what was derived from it (B-8): a derived
//! summary may be independently valuable, and cascading by default would make
//! one erasure destroy work nobody asked about. Derivatives are *marked*
//! `origin_erased` instead, so a recall trace can say the citation's origin
//! is gone rather than present the derived claim as if its source still
//! stood. Cascading is an explicit flag on the call and is reported in the
//! Decision.
//!
//! A backup taken *before* an erasure still holds everything the erasure
//! removed, including the digest keys, until that backup is discarded. That
//! is a property of backups rather than a gap in this module, and it is
//! stated in [`Erased::caveat`] and carried in every Decision this module
//! appends, rather than left for somebody to discover.

use aicortex_types::{
    Actor, ActorId, Importance, Memory, MemoryBody, MemoryId, MemoryKind, MemoryParts, ProjectKey,
    Provenance, Scope, ScopeKind, ShareKey, SourceRef, SourceSystem, Status, TrustClass, WorkKey,
};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Ledger, Outcome};
#[cfg(test)]
use rahi_store::ExecuteResult;
use rahi_store::{EraseScope, ReceiptKey, Receipts, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::DecisionOutbox;
use crate::curation_tables::ATOMIZER;
use crate::decision_key::DecisionKeyRepo;
use crate::decision_ref::{DecisionRefRepo, RefKind, validate_decision};
use crate::embedding_memory::EMBEDDING_NAMESPACE;
use crate::scope_repo::{ScopeId, ScopeRepo, seconds_to_sql};

/// The decision kind one erased memory is appended under (B-7).
pub const KIND_ERASE: &str = "memory.erase";

/// The decision kind a completed scope erasure is appended under (B-9).
pub const KIND_ERASE_SCOPE: &str = "memory.erase_scope";

/// The largest number of memories one leased erasure batch will claim (B-9).
///
/// A lease lives [`rahi_store::LEASE_TTL_SECONDS`], and a batch that does not
/// finish inside it is a batch whose holder may have been superseded. The
/// bound also keeps one transaction's statement count to something a store
/// can commit without a long stall on every other writer of the scope.
pub const MAX_ERASURE_BATCH: u32 = 500;

/// Maximum rows committed by one fully accounted erasure transaction.
///
/// Accounting adds statements to each row's sweep. Keep the current sweep
/// below the pinned engine's 2 MiB WAL entry ceiling even when the caller's
/// row ceiling is 500. The 5,000-row integration test exercises full batches
/// with receipt and derivative cleanup enabled. This is a row bound, not a
/// lease timing assumption.
pub const MAX_ACCOUNTED_ERASURE_BATCH: u32 = 200;

/// The most memories one [`Eraser::erase`] removes, the one asked for
/// included.
///
/// A cascade is one transaction, and a transaction must fit one engine log
/// entry. A memory adds a fixed set of statements that name it by id, so what
/// it costs does not depend on what its body holds.
pub const MAX_CASCADE_MEMORIES: usize = 500;

/// The code that opens the refusal of a cascade over
/// [`MAX_CASCADE_MEMORIES`].
pub const CASCADE_TOO_LARGE: &str = "cascade_too_large";

/// How many times one [`Eraser::erase`] prepares a cascade before it gives up
/// on a memory whose derived set keeps growing (D-20).
const CASCADE_ATTEMPTS: u32 = 4;

/// The column a stale cascade's last statement refuses to fill. No other
/// statement of a single-memory erasure can break its constraint, so the
/// store's error naming it means exactly that.
const STALE_CASCADE: &str = "erasure_receipt.ready";

/// The source system a tombstone's stripped provenance names.
const ERASED: &str = "erased";

/// The scope a tombstone of an erased scope names (D-24). A record that is
/// not JSON is replaced: it cannot be read, and may hold a name.
const BLANK_TOMBSTONES_SQL: &str = "UPDATE memory
    SET record = json_set(CASE WHEN json_valid(record) THEN record ELSE '{}' END,
        '$.scope', json(?2))
    WHERE scope_id = ?1 AND status = 'erased' AND CASE WHEN json_valid(record)
        THEN json_extract(record, '$.scope') IS NOT json(?2) ELSE 1 END";

/// The scope in the delivered receipts of single erasures (D-24). One that is
/// not delivered yet still has to reach the chain as it was written, and the
/// one of a run (B-12) names the scope by its id alone.
const BLANK_RECEIPTS_SQL: &str = "UPDATE erasure_receipt
    SET decision = CASE WHEN json_valid(decision)
        THEN json_set(decision, '$.payload.scope', ?2) ELSE '{}' END
    WHERE scope_id = ?1 AND target NOT IN ('', 'reconcile') AND delivered = 1
        AND CASE WHEN json_valid(decision)
            THEN json_extract(decision, '$.payload.scope') <> ?2 ELSE 1 END";

/// The notices of the scope's memories, each of which names the owner.
const FORGET_NOTICES_SQL: &str = "DELETE FROM outbox WHERE kind = 'memory'
    AND name IN (SELECT id FROM memory WHERE scope_id = ?1)";

/// On whose authority a memory is being erased (B-7).
///
/// Carried rather than inferred. The Decision names the subject that asked,
/// and a subject is the only identity this system has: there is no operator
/// back door here and no static key that could stand in for one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Authority {
    subject: Sub,
    reason_code: String,
    follows: Option<String>,
}

impl Authority {
    /// An erasure asked for by `subject`, with no code beyond the request.
    #[must_use]
    pub fn of(subject: Sub) -> Self {
        Self {
            subject,
            reason_code: "subject_request".to_owned(),
            follows: None,
        }
    }

    /// The same, carrying out what the erasure of Decision `decision` already
    /// covered. The Decision of this one names it.
    #[must_use]
    pub fn following(mut self, decision: impl Into<String>) -> Self {
        self.follows = Some(decision.into());
        self
    }

    /// The same, under a named policy: a retention rule, a legal hold lift.
    ///
    /// A short code, never a sentence about the memory: this value reaches
    /// the chain, and a free-text justification is exactly the field somebody
    /// eventually pastes content into. Spec 024 B-2 closes the set: a code
    /// that is not a [`crate::ReasonCode`] makes the erasure refuse with
    /// [`Error::Validation`] before it stages anything.
    #[must_use]
    pub fn because(mut self, reason_code: impl Into<String>) -> Self {
        self.reason_code = reason_code.into();
        self
    }

    /// The subject the Decision names.
    #[must_use]
    pub const fn subject(&self) -> &Sub {
        &self.subject
    }

    /// The policy code the Decision names.
    #[must_use]
    pub fn reason_code(&self) -> &str {
        &self.reason_code
    }
}

/// One table an erasure sweeps, and how a memory is named in it.
///
/// A declared shape rather than a hand-written `DELETE` per table, because
/// "erasure reaches every derivative" is frozen on this file and a sweep
/// written once is a sweep that cannot be half-updated when a table is added.
/// Every entry carries its scope column too: a deletion names its scope in
/// the predicate like every other statement in this crate (012 B-3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Derivative {
    /// The table the rows live in.
    pub table: &'static str,
    /// The column holding the memory's id.
    pub memory_column: &'static str,
    /// The column holding the scope's id.
    pub scope_column: &'static str,
}

impl Derivative {
    /// A derivative table keyed by memory and scope.
    #[must_use]
    pub const fn new(
        table: &'static str,
        memory_column: &'static str,
        scope_column: &'static str,
    ) -> Self {
        Self {
            table,
            memory_column,
            scope_column,
        }
    }
}

/// The derivative tables *this* schema version carries (B-7).
///
/// `decision_key` is not here: its destruction is B-11's own obligation and
/// goes through the two staging calls spec 013 wrote for it
/// ([`DecisionKeyRepo::stage_destroy_for_memory`],
/// [`DecisionKeyRepo::stage_destroy_for_scope`]), which is also where a scope
/// erasure reaches the keys of *refusals*, which stored no row at all.
/// Naming it as an ordinary derivative would hide a frozen invariant inside a
/// loop.
pub const DERIVATIVES: &[Derivative] = &[
    // Spec 068 B-6: the operator justification is erased with its memory.
    Derivative::new("gate_override", "memory_id", "scope_id"),
    // Spec 016 B-5: the text index's postings. `stage_sweep` releases their
    // `token_df` counts first, while the postings still exist.
    Derivative::new("chunk_token", "memory_id", "scope_id"),
    // Embeddings reference chunks, so erase them first.
    Derivative::new("embedding", "memory_id", "scope_id"),
    Derivative::new("chunk", "memory_id", "scope_id"),
    Derivative::new("provenance", "memory_id", "scope_id"),
    Derivative::new("memory_derivation", "memory_id", "scope_id"),
    Derivative::new("memory_source", "memory_id", "scope_id"),
    // Spec 017 FR-006: what the graph derived from the memory. An edge left
    // with no source is marked `origin_erased` by `stage_sweep`.
    Derivative::new("mention", "memory_id", "scope_id"),
    Derivative::new("edge_source", "memory_id", "scope_id"),
    Derivative::new("extraction", "memory_id", "scope_id"),
    // Spec 040 B-11: where a captured query found the memory.
    Derivative::new("query_capture_result", "memory_id", "scope_id"),
];

/// The derivative tables later specs add, named here before they exist.
///
/// B-7 requires erasure to reach every index entry. A table a later spec
/// owns is named here until its migration lands, because sweeping a table
/// that does not exist fails every erasure: SQLite refuses the `DELETE` and
/// the whole transaction rolls back. Naming it anyway is the difference
/// between a requirement deferred and a requirement forgotten.
///
/// Empty since spec 016 moved its `chunk_token` entry into [`DERIVATIVES`]
/// with the migration that creates the table. [`Eraser::also`] still
/// registers a derivative against a table a caller has created.
pub const PLANNED: &[Derivative] = &[];

/// What one erasure did (B-7, B-8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Erased {
    /// The memory that is now a tombstone.
    pub memory: MemoryId,
    /// How many derivative rows were removed, across every swept table and
    /// the digest keys.
    pub removed_derivatives: u64,
    /// How many Decision digest keys were destroyed (B-11).
    pub keys_destroyed: u64,
    /// How many memories derived from this one were marked `origin_erased`
    /// rather than erased (B-8).
    pub marked: u64,
    /// The memories erased along with this one: its parts, when the atomizer
    /// split it, and everything derived from it when cascading was asked for.
    pub cascaded: Vec<MemoryId>,
    /// The Decision this erasure appended.
    pub decision: DecisionId,
}

/// A single-memory erasure prepared from consistent reads and ready to stage.
///
/// Its fields are intentionally private. Preparation captures the guarded
/// tombstones, derivative sweep, digest-key destruction, durable receipt,
/// accounting, and ready marker. The value can then be consumed exactly once
/// into a caller-owned transaction.
#[derive(Debug)]
pub struct PreparedErasure {
    scope_id: ScopeId,
    target: String,
    statements: Vec<Statement>,
    staged: Erased,
}

impl Erased {
    /// What an erasure does *not* claim, in so many words (FR-007).
    ///
    /// A backup taken before the erasure still holds the rows it removed,
    /// including the digest keys that make a chained digest confirmable,
    /// until that backup is discarded. Returned as a value rather than left
    /// in a comment because spec 013 FR-008 forbids a surface from implying
    /// otherwise, and the honest sentence has to exist somewhere a surface
    /// can reach for it.
    #[must_use]
    pub const fn caveat() -> &'static str {
        "a backup taken before this erasure still holds the erased rows and their Decision \
         digest keys until that backup is discarded; erasure reaches the live store, not \
         copies already taken from it"
    }
}

/// One erasure, as a value (B-7).
///
/// The parameters are a struct rather than a parameter list because an
/// erasure is the one call in this crate where getting an argument in the
/// wrong position is unrecoverable. `scope` and `memory` are both ids and
/// `cascade` is a bare `bool`; a positional call site that transposed any of
/// them would compile and destroy the wrong thing. Named fields make that a
/// typo the compiler catches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Erasure<'a> {
    /// The scope the memory lives in. Every statement names it (012 B-3).
    pub scope: &'a Scope,
    /// The memory to forget.
    pub memory: MemoryId,
    /// On whose authority, which the Decision names.
    pub authority: &'a Authority,
    /// Whether to erase what was derived from it as well (B-8). Off by
    /// default: a derived summary may be independently valuable, so cascading
    /// is something a caller asks for rather than something it inherits.
    pub cascade: bool,
    /// When. Supplied rather than read from a clock, because this crate reads
    /// no clock: the time a write records is the caller's, and a test that
    /// could not choose it could not assert about it.
    pub at: UnixSeconds,
}

impl<'a> Erasure<'a> {
    /// Erase one memory, leaving what was derived from it standing, except
    /// the parts the atomizer made of it (B-8).
    #[must_use]
    pub const fn new(
        scope: &'a Scope,
        memory: MemoryId,
        authority: &'a Authority,
        at: UnixSeconds,
    ) -> Self {
        Self {
            scope,
            memory,
            authority,
            cascade: false,
            at,
        }
    }

    /// The same, erasing everything derived from it too (B-8).
    #[must_use]
    pub const fn cascading(mut self) -> Self {
        self.cascade = true;
        self
    }
}

/// What a scope erasure did (B-9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeErased {
    /// How many batches it took, across every run that contributed.
    pub batches: u64,
    /// How many memories became tombstones.
    pub memories: u64,
    /// How many derivative rows were removed in total.
    pub removed_derivatives: u64,
    /// How many Decision digest keys were destroyed, including the keys of
    /// refusals that never stored a row (B-11).
    pub keys_destroyed: u64,
    /// The single Decision appended at completion.
    pub decision: DecisionId,
}

/// The erasure of one memory or one scope.
///
/// Holds the sweep, which is the only part of erasure that varies: which
/// tables carry derivatives changes as specs 015 and 016 land, and nothing
/// else about forgetting does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Eraser {
    derivatives: Vec<Derivative>,
    #[cfg(test)]
    fault: Option<Fault>,
}

impl Default for Eraser {
    fn default() -> Self {
        Self {
            derivatives: DERIVATIVES.to_vec(),
            #[cfg(test)]
            fault: None,
        }
    }
}

const TOMBSTONE_SQL: &str = "UPDATE memory
    SET status = 'erased', superseded_by = NULL, fingerprint = '', body_bytes = 0,
        valid_until = NULL, updated = $1, record = $2
    WHERE scope_id = $3 AND id = $4 AND status <> 'erased'";

/// Move only a row that is still live when this transaction executes. The
/// source bucket comes from the row, not from the earlier shell read: expiry
/// or another erasure may have committed in between. Both counter statements
/// precede the tombstone, inside the same SQLite transaction.
const DECREMENT_SQL: &str = "INSERT INTO scope_counter (scope_id, kind, status, count)
    SELECT scope_id, kind, status, -1 FROM memory
    WHERE scope_id = $1 AND id = $2 AND status <> 'erased'
    ON CONFLICT (scope_id, kind, status)
    DO UPDATE SET count = scope_counter.count - 1";

const INCREMENT_ERASED_SQL: &str = "INSERT INTO scope_counter (scope_id, kind, status, count)
    SELECT scope_id, kind, 'erased', 1 FROM memory
    WHERE scope_id = $1 AND id = $2 AND status <> 'erased'
    ON CONFLICT (scope_id, kind, status)
    DO UPDATE SET count = scope_counter.count + 1";

/// Mark every memory derived from the erased one (B-8).
///
/// The subquery names the scope too, so a derivative in another scope is not
/// reached: a cross-scope derivation is not a relationship this system
/// exposes (012 B-9).
pub(crate) const MARK_DERIVED_SQL: &str = "UPDATE memory SET origin_erased = 1
    WHERE scope_id = ?1 AND origin_erased = 0 AND status <> 'erased' AND id IN (
        SELECT memory_id FROM memory_derivation
        WHERE scope_id = ?1 AND parent_id IN (SELECT value FROM json_each(?2))
    )";

// The claims citing any memory of an erasure, the cascaded ones included
// (052 B-12): `?2` is the list of their ids.
const MARK_SOURCE_CLAIMS_SQL: &str = "UPDATE claim_history SET origin_erased = 1
    WHERE scope_id = ?1 AND erased = 0 AND claim_id IN (
        SELECT claim_id FROM claim_source WHERE scope_id = ?1
            AND source_memory_id IN (SELECT value FROM json_each(?2))
    )";

pub(crate) const ERASE_SOURCE_CLAIMS_SQL: &str = "UPDATE claim_history
    SET subject_key = '', slot_key = NULL, claim = NULL, hostile_content = 0,
        origin_erased = 1, erased = 1
    WHERE scope_id = ?1 AND erased = 0 AND claim_id IN (
        SELECT claim_id FROM claim_source WHERE scope_id = ?1
            AND source_memory_id IN (SELECT value FROM json_each(?2))
    )";

const SCRUB_SOURCE_RELATIONS_SQL: &str = "UPDATE claim_relation SET document = NULL
    WHERE scope_id = ?1 AND from_claim_id IN (
        SELECT claim_id FROM claim_source WHERE scope_id = ?1
            AND source_memory_id IN (SELECT value FROM json_each(?2))
    )";

const SCRUB_SOURCE_ADMISSIONS_SQL: &str = "UPDATE claim_admission
    SET evidence = '[]', relations = '[]' WHERE scope_id = ?1 AND claim_id IN (
        SELECT claim_id FROM claim_source WHERE scope_id = ?1
            AND source_memory_id IN (SELECT value FROM json_each(?2))
    )";

// The column is NOT NULL: JSON `null` is the erased retraction (052 B-12).
const SCRUB_SOURCE_RETRACTIONS_SQL: &str = "UPDATE claim_retraction SET document = 'null'
    WHERE scope_id = ?1 AND target_claim_id IN (
        SELECT claim_id FROM claim_source WHERE scope_id = ?1
            AND source_memory_id IN (SELECT value FROM json_each(?2))
    )";

/// Remove the text of a retraction citing an erased memory, by derivation or by
/// a span, and keep the retraction (052 D-20).
///
/// `null` would undo it, because history reads skip `null`. What stays is what
/// makes it a retraction: its target, who made it, its times, and the ids it
/// was derived from, which resolve to tombstones. A document that is not JSON
/// is passed over, so one damaged row cannot stop every cascade of its scope.
pub(crate) const REDACT_CITING_RETRACTIONS_SQL: &str = "UPDATE claim_retraction
    SET document = json_set(document, '$.reason', '', '$.provenance', json_object(
        'source', json_object('system', ?3),
        'captured_at', json_extract(document, '$.provenance.captured_at'),
        'ingested_at', json_extract(document, '$.provenance.ingested_at'),
        'derived_from', json(COALESCE(
            json_extract(document, '$.provenance.derived_from'), '[]'))))
    WHERE scope_id = ?1 AND CASE WHEN json_valid(document) THEN
        EXISTS (SELECT 1 FROM json_each(document, '$.provenance.derived_from') AS parent
            WHERE parent.value IN (SELECT value FROM json_each(?2)))
        OR EXISTS (SELECT 1 FROM json_each(document, '$.provenance.spans') AS span
            WHERE json_extract(span.value, '$.source') IN (SELECT value FROM json_each(?2)))
    ELSE 0 END";

/// Finish a single-memory erasure that does not cascade, or abort its
/// transaction when a part of the memory is still live (B-8, D-28), as
/// [`READY_CASCADE_SQL`] does. `?3` is the list of the erased ids.
const READY_SQL: &str = "UPDATE erasure_receipt SET ready = CASE WHEN EXISTS (
        SELECT 1 FROM memory_derivation
        JOIN provenance ON provenance.scope_id = memory_derivation.scope_id
            AND provenance.memory_id = memory_derivation.memory_id
        WHERE memory_derivation.scope_id = ?1 AND provenance.extractor_name = ?4
            AND memory_derivation.parent_id IN (SELECT value FROM json_each(?3))
    ) THEN NULL ELSE 1 END WHERE scope_id = ?1 AND target = ?2";

/// Finish a cascade, or abort its transaction when a memory derived from the
/// target is still live (B-8, D-20), or a part of any memory it erases (D-28).
///
/// `ready` is NOT NULL. This runs after the tombstones, so a live derivative
/// is one the prepared list does not hold: it was stored after the list was
/// read.
const READY_CASCADE_SQL: &str = "UPDATE erasure_receipt SET ready = CASE WHEN EXISTS (
        SELECT 1 FROM memory_derivation
        JOIN memory ON memory.scope_id = memory_derivation.scope_id
            AND memory.id = memory_derivation.memory_id
        WHERE memory_derivation.scope_id = ?1 AND memory_derivation.parent_id = ?2
            AND memory.status <> 'erased'
    ) OR EXISTS (
        SELECT 1 FROM memory_derivation
        JOIN provenance ON provenance.scope_id = memory_derivation.scope_id
            AND provenance.memory_id = memory_derivation.memory_id
        WHERE memory_derivation.scope_id = ?1 AND provenance.extractor_name = ?4
            AND memory_derivation.parent_id IN (SELECT value FROM json_each(?3))
    ) THEN NULL ELSE 1 END WHERE scope_id = ?1 AND target = ?2";

/// Whether a scope holds anything a finished erasure did not see (B-9, D-17).
///
/// Every table a scope erasure empties whose rows can arrive without a memory
/// is named here, beside its deletion: one that is left out survives the next
/// request, which then replays the finished erasure.
pub(crate) const SCOPE_HAS_WORK_SQL: &str = "SELECT id FROM (
    SELECT id FROM memory WHERE scope_id = ?1 AND status <> 'erased'
    UNION ALL SELECT key_id FROM decision_key WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM claim_history WHERE scope_id = ?1 AND erased = 0
    UNION ALL SELECT scope_id FROM claim_proposal WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM claim_admission WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM claim_retraction WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM webhook_binding WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM webhook_link WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM webhook_attempt WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM recall_trace WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM ingest_run WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM ingest_cursor WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM ingest_item WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM import_run WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM entity WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM curation_worker WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM curation_budget WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM curation_position WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM curation_run WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM review_item WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM source_credentials WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM embedding_spend WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM embedding_pass_marker WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM work_claim WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM working_memory WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM query_capture WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM query_capture_setting WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM coordination_head WHERE scope_id = ?1
    UNION ALL SELECT scope_id FROM coordination_grant WHERE scope_id = ?1
) LIMIT 1";

const ERASE_SCOPE_CLAIMS_SQL: &str = "UPDATE claim_history
    SET subject_key = '', slot_key = NULL, claim = NULL, hostile_content = 0,
        origin_erased = 1, erased = 1 WHERE scope_id = ?1 AND erased = 0";

const DERIVED_SQL: &str = "SELECT memory_id AS id FROM memory_derivation
    WHERE scope_id = ?1 AND parent_id = ?2 ORDER BY memory_id LIMIT ?3";

/// The parts the atomizer made of any memory in the list `?2`, and the parts of
/// those (B-8, D-28), by the extractor each part names. `UNION` keeps each id
/// once, so rows that name each other end the search, and it stops at `?4` ids,
/// the listed ones included. An erased memory has no provenance row.
const PARTS_SQL: &str = "WITH RECURSIVE part (id) AS (
        SELECT value FROM json_each(?2)
        UNION
        SELECT memory_derivation.memory_id FROM part
        JOIN memory_derivation ON memory_derivation.scope_id = ?1
            AND memory_derivation.parent_id = part.id
        JOIN provenance ON provenance.scope_id = memory_derivation.scope_id
            AND provenance.memory_id = memory_derivation.memory_id
        WHERE provenance.extractor_name = ?3
        LIMIT ?4
    )
    SELECT id FROM part WHERE id NOT IN (SELECT value FROM json_each(?2))
    ORDER BY id";

const SHELL_SQL: &str = "SELECT id, kind, status, created FROM memory
    WHERE scope_id = $1 AND id = $2 AND status <> 'erased'";

/// The next batch of a scope erasure: whatever is not a tombstone yet (B-9).
///
/// Resumption needs no cursor because the work is defined by what is left. A
/// crash loses at most the batch in flight, and rerunning the pass picks up
/// exactly the memories the crashed batch did not commit.
const BATCH_SQL: &str = "SELECT id, kind, status, created FROM memory
    WHERE scope_id = $1 AND status <> 'erased' ORDER BY id LIMIT $2";

/// Totals are scoped to one durable operation, including all resumed runs.
/// A count that is not an integer is reported in `damaged` rather than failing
/// the read, so an error of this statement is always the store's own.
const JOURNAL_READ_SQL: &str = "SELECT COUNT(*) AS batches,
        CAST(COALESCE(SUM(memories), 0) AS INTEGER) AS memories,
        CAST(COALESCE(SUM(derivatives), 0) AS INTEGER) AS derivatives,
        CAST(COALESCE(SUM(keys_destroyed), 0) AS INTEGER) AS keys_destroyed,
        CAST(COALESCE(SUM(marked), 0) AS INTEGER) AS marked,
        COALESCE(SUM(typeof(memories) <> 'integer' OR typeof(derivatives) <> 'integer'
            OR typeof(keys_destroyed) <> 'integer' OR typeof(marked) <> 'integer'), 0) AS damaged
    FROM erasure_journal WHERE scope_id = $1 AND operation = $2";

#[derive(Debug, Deserialize)]
pub(crate) struct Receipt {
    pub(crate) decision_id: String,
    pub(crate) decision: String,
    pub(crate) ready: i64,
    pub(crate) delivered: i64,
}

#[derive(Debug, Deserialize)]
struct Undelivered {
    scope_id: String,
    target: String,
    decision_id: String,
    decision: String,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    Journal,
    AfterCommit,
    AfterHandoff,
}

#[derive(Debug, Deserialize)]
struct ShellRow {
    id: String,
    kind: String,
    status: String,
    created: i64,
}

#[derive(Debug, Deserialize)]
struct IdRow {
    id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct JournalRow {
    batches: i64,
    memories: i64,
    derivatives: i64,
    keys_destroyed: i64,
    marked: i64,
    damaged: i64,
}

impl Eraser {
    /// An eraser sweeping the derivatives this schema version carries.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same, also sweeping `derivative`.
    ///
    /// For a table this schema version does not carry yet: a later spec
    /// moves its [`PLANNED`] entry into [`DERIVATIVES`] when its migration
    /// lands, and until then a caller that has created the table itself
    /// registers it here. Registering a table that does not exist fails the erasure rather
    /// than silently skipping it, which is the right way round for an
    /// invariant that is frozen.
    #[must_use]
    pub fn also(mut self, derivative: Derivative) -> Self {
        if !self.derivatives.contains(&derivative) {
            self.derivatives.push(derivative);
        }
        self
    }

    /// The tables this eraser sweeps.
    #[must_use]
    pub fn derivatives(&self) -> &[Derivative] {
        &self.derivatives
    }

    /// Prepare one memory erasure without opening or committing a transaction.
    ///
    /// The derived memories it erases are listed here: all of them for a
    /// cascade, and the atomizer's parts of the memory for any erasure (B-8,
    /// D-28). If another one is stored before the caller commits, the commit
    /// fails with [`Error::Conflict`] and changes nothing: see
    /// [`Self::must_prepare_again`].
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] when a durable receipt already owns this target,
    /// [`Error::Validation`] when the memory is not an erasable row of this
    /// scope, or the store's error while reading the guarded inputs.
    pub async fn prepare_erase(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        id: MemoryId,
        cascade: bool,
        authority: &Authority,
        now: UnixSeconds,
    ) -> Result<PreparedErasure, Error> {
        let scope_id = ScopeId::of(scope);
        let target = id.to_string();
        if self.receipt(store, &scope_id, &target).await?.is_some() {
            return Err(Error::Conflict(format!(
                "memory {id} already has a durable erasure receipt"
            )));
        }
        let Some(shell) = self.shell(store, &scope_id, id).await? else {
            return Err(Error::Validation(format!(
                "memory {id} is not an erasable row of this scope"
            )));
        };

        let mut cascaded = if cascade {
            self.derived_of(store, &scope_id, id).await?
        } else {
            Vec::new()
        };
        for part in self.parts_of(store, &scope_id, id, &cascaded).await? {
            if !cascaded.contains(&part) {
                cascaded.push(part);
            }
        }
        if cascaded.len() >= MAX_CASCADE_MEMORIES {
            let first: Vec<String> = cascaded.iter().take(10).map(ToString::to_string).collect();
            return Err(Error::Validation(format!(
                "{CASCADE_TOO_LARGE}: one erasure removes at most {MAX_CASCADE_MEMORIES} memories, \
                 the one asked for included, and memory {id} has more than {} derived ones; \
                 nothing was erased. Erase some derived memories on their own, then repeat \
                 this. The first are {}",
                MAX_CASCADE_MEMORIES - 1,
                first.join(", ")
            )));
        }
        let mut shells = vec![shell];
        for derived in &cascaded {
            if let Some(shell) = self.shell(store, &scope_id, *derived).await? {
                shells.push(shell);
            }
        }

        let ids: Vec<String> = shells.iter().map(|shell| shell.id.to_string()).collect();
        let erased = serde_json::to_string(&ids).map_err(json_error)?;
        let mut txn = TxnBuilder::new();
        // Spec 017 B-11: outside every counted span, like the uncount.
        crate::graph_tables::stage_forget_names(&mut txn, scope_id.as_str(), &erased);
        crate::review_tables::stage_forget_reasons(&mut txn, scope_id.as_str(), &erased);
        let sweep = self.stage_sweep(&mut txn, &scope_id, &shells);
        let keys_at = txn.len();
        for shell in &shells {
            DecisionKeyRepo::stage_destroy_for_memory(&mut txn, scope, shell.id);
        }
        let keys = keys_at..txn.len();
        let tombstones = stage_tombstones(&mut txn, scope, &scope_id, &shells, now)?;
        let queue = stage_embedding_queue_erasure(&mut txn, &scope_id, &shells, now)?;
        // Spec 030 B-4, D-4: the source mappings of these memories, in one
        // statement outside every counted span. Not a `DERIVATIVES` entry,
        // which costs a statement per memory per table.
        crate::ingest_tables::stage_memory_erasure(&mut txn, scope_id.as_str(), &ids);
        // Spec 042 D-18: what an import mapped to these memories, likewise.
        let decision_id = format!("{KIND_ERASE}-{id}");
        crate::import_tables::stage_memory_erasure(
            &mut txn,
            scope_id.as_str(),
            &ids,
            cascade.then_some(decision_id.as_str()),
        )?;
        crate::embedding_pass_table::stage_memories_unmarked(&mut txn, scope_id.as_str(), &erased);
        // Spec 051 B-2: what a proposal holds of these memories.
        crate::ClaimProposalRepo::stage_forget(&mut txn, &scope_id, &erased);
        let mark_at = txn.len();
        txn.push(Statement::with_params(
            MARK_DERIVED_SQL,
            vec![Value::from(&scope_id), Value::from(erased.clone())],
        ));
        txn.push(Statement::with_params(
            if cascade {
                ERASE_SOURCE_CLAIMS_SQL
            } else {
                MARK_SOURCE_CLAIMS_SQL
            },
            vec![Value::from(&scope_id), Value::from(erased.clone())],
        ));
        if cascade {
            for statement in [
                SCRUB_SOURCE_RELATIONS_SQL,
                SCRUB_SOURCE_ADMISSIONS_SQL,
                SCRUB_SOURCE_RETRACTIONS_SQL,
            ] {
                txn.push(Statement::with_params(
                    statement,
                    vec![Value::from(&scope_id), Value::from(erased.clone())],
                ));
            }
            txn.push(Statement::with_params(
                REDACT_CITING_RETRACTIONS_SQL,
                vec![
                    Value::from(&scope_id),
                    Value::from(erased.clone()),
                    Value::from(ERASED),
                ],
            ));
        }

        let mut payload = serde_json::json!({
            "scope": scope.to_string(), "memory_id": target,
            "authority": authority.subject().as_str(), "reason_code": authority.reason_code(),
            "cascade": cascade,
            "cascaded": cascaded.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "caveat": Erased::caveat(),
        });
        if let (Some(follows), Some(fields)) = (&authority.follows, payload.as_object_mut()) {
            fields.insert("follows".to_owned(), follows.as_str().into());
        }
        let decision = Decision::new(
            DecisionId::new(decision_id),
            DecisionKind::new(KIND_ERASE),
            authority.subject().clone(),
            Outcome::Allow,
            "a memory was erased and its derivatives removed",
        )
        .with_payload(payload);
        // B-2 of spec 024: the code is one of the closed set, and nothing in
        // the payload names content.
        validate_decision(&decision)?;
        let mut statements = vec![receipt_insert(&scope_id, &target, &decision)?];
        statements.extend(accounted_batch(
            txn,
            &scope_id,
            decision.id.as_str(),
            now,
            &Counts {
                sweep,
                keys,
                queue,
                tombstones,
                marked: Some(mark_at),
            },
        ));
        // Spec 024 B-3, B-5: each memory this erasure reaches keeps a
        // reference to the Decision, in the transaction that tombstones it, so
        // its history says it was erased after its content is gone.
        for shell in &shells {
            statements.push(DecisionRefRepo::statement(
                scope,
                shell.id,
                decision.id.as_str(),
                RefKind::Erase,
                now,
            ));
        }
        statements.push(Statement::with_params(
            if cascade {
                READY_CASCADE_SQL
            } else {
                READY_SQL
            },
            vec![
                Value::from(&scope_id),
                Value::from(target.clone()),
                Value::from(erased),
                Value::from(ATOMIZER),
            ],
        ));
        self.inject_journal_failure(&mut statements);

        Ok(PreparedErasure {
            scope_id,
            target,
            statements,
            staged: Erased {
                memory: id,
                removed_derivatives: 0,
                keys_destroyed: 0,
                marked: 0,
                cascaded,
                decision: decision.id,
            },
        })
    }

    /// Consume a prepared erasure into the caller's transaction.
    ///
    /// The returned value identifies the staged operation. Its dynamic row
    /// counts remain zero: the committed receipt holds them, and
    /// [`DecisionOutbox::drain`] hands its Decision to the chain, so a host
    /// that drains the outbox has nothing further to call.
    ///
    /// # Errors
    ///
    /// This staging operation currently has no fallible conversion, but the
    /// result keeps the host seam forward-compatible with guarded staging.
    /// The caller's commit can fail with [`Error::Conflict`]:
    /// [`Self::must_prepare_again`] tells a stale cascade from other causes.
    pub fn stage_erase(txn: &mut TxnBuilder, prepared: PreparedErasure) -> Result<Erased, Error> {
        for statement in prepared.statements {
            txn.push(statement);
        }
        Ok(prepared.staged)
    }

    /// Whether `error`, from committing a staged erasure, says that a memory
    /// derived from the target was stored after the cascade was prepared.
    ///
    /// Nothing of that transaction committed. Discard it, call
    /// [`Self::prepare_erase`] again, and stage and commit the new value.
    /// Staging the same derived memory in the erasing transaction itself
    /// conflicts every time: commit it first, or leave it out.
    #[must_use]
    pub fn must_prepare_again(error: &Error) -> bool {
        matches!(error, Error::Conflict(detail) if detail.contains(STALE_CASCADE))
    }

    /// Erase one memory (B-7, B-8, B-11).
    ///
    /// Every removal is one transaction: the body is replaced by a tombstone,
    /// the derivative rows go, the derivation rows naming this memory as a
    /// child go, its provenance detail and its source log go, and its
    /// Decision digest keys are destroyed, or none of it happens. A partial
    /// erasure is worse than none, because it is an erasure somebody has been
    /// told about.
    ///
    /// The Decision is handed to the outbox *after* the transaction commits.
    /// That order is deliberate. The chain is append-only: a Decision appended
    /// first and then not carried out would be a permanent, unretractable
    /// claim that content was destroyed when it was not. The other way round,
    /// a durable receipt commits with destruction, so a retry delivers the
    /// original Decision without repeating the destructive transaction.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when the memory is not a row of this scope or is
    /// a tombstone without a receipt; [`Error::Conflict`] when a cascade met a
    /// newly derived memory on every one of a bounded number of attempts, with
    /// nothing erased; or the store's error.
    pub async fn erase(
        &self,
        store: &StoreHandle,
        ledger: &Ledger,
        request: &Erasure<'_>,
    ) -> Result<Erased, Error> {
        let Erasure {
            scope,
            memory: id,
            authority,
            cascade,
            at: now,
        } = *request;
        let scope_id = ScopeId::of(scope);
        let target = id.to_string();
        if let Some(receipt) = self.receipt(store, &scope_id, &target).await? {
            return self
                .deliver_memory(store, ledger, &scope_id, &target, receipt, now)
                .await;
        }
        let prepared = self
            .prepare_erase(store, scope, id, cascade, authority, now)
            .await?;
        self.erase_prepared(store, ledger, request, prepared).await
    }

    /// Commit `prepared` and deliver its Decision, preparing again while a
    /// newly derived memory makes a cascade stale (D-20).
    async fn erase_prepared(
        &self,
        store: &StoreHandle,
        ledger: &Ledger,
        request: &Erasure<'_>,
        mut prepared: PreparedErasure,
    ) -> Result<Erased, Error> {
        let Erasure {
            scope,
            memory: id,
            authority,
            cascade,
            at: now,
        } = *request;
        let scope_id = ScopeId::of(scope);
        let target = id.to_string();
        let mut attempt = 1;
        loop {
            debug_assert_eq!(prepared.scope_id, scope_id);
            debug_assert_eq!(prepared.target, target);
            let mut txn = TxnBuilder::new();
            let _staged = Self::stage_erase(&mut txn, prepared)?;
            let Err(error) = store.txn(txn.into_statements()).await else {
                break;
            };
            // A racing request may have committed the same receipt. Only
            // that durable receipt can turn this failure into a safe retry.
            if let Some(receipt) = self.receipt(store, &scope_id, &target).await? {
                return self
                    .deliver_memory(store, ledger, &scope_id, &target, receipt, now)
                    .await;
            }
            if !Self::must_prepare_again(&error) {
                return Err(error);
            }
            if attempt == CASCADE_ATTEMPTS {
                return Err(Error::Conflict(format!(
                    "memories derived from {id} kept arriving while its erasure was prepared, \
                     {CASCADE_ATTEMPTS} times over; nothing was erased. Repeat the erasure"
                )));
            }
            attempt += 1;
            prepared = self
                .prepare_erase(store, scope, id, cascade, authority, now)
                .await?;
        }
        self.after_commit()?;
        let receipt = self.required_receipt(store, &scope_id, &target).await?;
        self.deliver_memory(store, ledger, &scope_id, &target, receipt, now)
            .await
    }

    /// Erase every memory in a scope, in bounded batches under a lease (B-9).
    ///
    /// The same operation as [`Self::erase`] over the whole scope, and the
    /// same transaction boundary: one batch is one commit. Resumable after a
    /// crash without a cursor, because the next batch is whatever is not a
    /// tombstone yet; rerunning after an interruption picks up exactly the
    /// memories the interrupted batch did not commit, and rerunning after
    /// completion returns its original receipt. New captures or keys start a
    /// new operation once the earlier Decision has been handed to the outbox.
    ///
    /// Every batch destroys the scope's digest keys, not only the keys of the
    /// memories in that batch, and a final destruction runs after the last
    /// batch. `DELETE` is idempotent, so the repetition costs one indexed
    /// statement per batch, and it is what reaches the keys of refusals,
    /// which stored no row at all and are therefore in no batch (013 B-9,
    /// 014 B-11). A scope that holds nothing but refusals still has its keys
    /// destroyed, which is the case a per-memory sweep would miss entirely.
    ///
    /// One Decision at completion, with the per-batch progress in the journal
    /// rather than in the chain: a Decision per batch would put the shape and
    /// the size of somebody's scope into an append-only record.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when `batch` is zero or above
    /// [`MAX_ERASURE_BATCH`]; or the store's error.
    ///
    /// The pinned chassis has a stale-lease release defect. Spec 014's dated
    /// Status note records the reproduced TTL-handoff blocker; SQL batch
    /// idempotency does not establish safety of the lock subsystem itself.
    pub async fn erase_scope(
        &self,
        store: &StoreHandle,
        ledger: &Ledger,
        scope: &Scope,
        authority: &Authority,
        batch: u32,
        now: UnixSeconds,
    ) -> Result<ScopeErased, Error> {
        if batch == 0 || batch > MAX_ERASURE_BATCH {
            return Err(Error::Validation(format!(
                "an erasure batch of {batch} is not between 1 and {MAX_ERASURE_BATCH}"
            )));
        }
        let scope_id = ScopeId::of(scope);
        let lease = store.lease(&erasure_lease_key(&scope_id)).await?;
        let result = self
            .scope_under_lease(store, ledger, scope, authority, batch, now)
            .await;
        lease.release().await;
        result
    }

    async fn scope_under_lease(
        &self,
        store: &StoreHandle,
        _ledger: &Ledger,
        scope: &Scope,
        authority: &Authority,
        batch: u32,
        now: UnixSeconds,
    ) -> Result<ScopeErased, Error> {
        let scope_id = ScopeId::of(scope);
        let previous = self.receipt(store, &scope_id, "").await?;
        let has_work: Vec<IdRow> = store
            .query_consistent(SCOPE_HAS_WORK_SQL, vec![Value::from(&scope_id)])
            .await?;
        // A completed operation is replayed unless something arrived since.
        // Pending receipt hand-off always wins over starting another operation.
        let start = previous
            .as_ref()
            .is_none_or(|r| r.delivered == 1 && !has_work.is_empty());
        if start {
            let legacy: Vec<IdRow> = store
                .query_consistent(
                    "SELECT operation AS id FROM erasure_journal
                 WHERE scope_id = $1 AND operation = 'legacy' LIMIT 1",
                    vec![Value::from(&scope_id)],
                )
                .await?;
            if !legacy.is_empty() {
                return Err(Error::Integrity(
                    "legacy erasure progress has no durable key totals; reconcile it before resuming".into()));
            }
            let decision = Decision::new(
                DecisionId::new(format!("{KIND_ERASE_SCOPE}-{}", MemoryId::now_v7())),
                DecisionKind::new(KIND_ERASE_SCOPE),
                authority.subject().clone(),
                Outcome::Allow,
                "a scope was erased and its derivatives removed",
            )
            .with_payload(serde_json::json!({
                "scope": unnamed(scope), "scope_id": scope_id.as_str(),
                "authority": authority.subject().as_str(),
                "reason_code": authority.reason_code(), "caveat": Erased::caveat(),
            }));
            validate_decision(&decision)?;
            store.txn(vec![
                Statement::with_params(
                    "DELETE FROM erasure_receipt WHERE scope_id = $1 AND target = '' AND delivered = 1",
                    vec![Value::from(&scope_id)]),
                receipt_insert(&scope_id, "", &decision)?,
            ]).await?;
        }
        let mut receipt = self.required_receipt(store, &scope_id, "").await?;
        if receipt.ready == 0 {
            loop {
                let drained = self
                    .drain_one_batch(store, scope, &receipt.decision_id, batch, now)
                    .await?;
                self.after_commit()?;
                if drained {
                    break;
                }
            }
            receipt = self.required_receipt(store, &scope_id, "").await?;
        }
        let totals = self.journal(store, &scope_id, &receipt.decision_id).await?;
        let decision = self
            .deliver(store, &scope_id, "", &receipt, &totals, now)
            .await?;
        Ok(ScopeErased {
            batches: nonnegative(totals.batches),
            memories: nonnegative(totals.memories),
            removed_derivatives: nonnegative(totals.derivatives),
            keys_destroyed: nonnegative(totals.keys_destroyed),
            decision: decision.id,
        })
    }

    /// Destruction, actual-row accounting and completion readiness commit
    /// together. A crash cannot leave a tombstone without its batch report.
    async fn drain_one_batch(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        operation: &str,
        batch: u32,
        now: UnixSeconds,
    ) -> Result<bool, Error> {
        let scope_id = ScopeId::of(scope);
        let rows: Vec<ShellRow> = store
            .query_consistent(
                BATCH_SQL,
                vec![
                    Value::from(&scope_id),
                    Value::Integer(i64::from(batch.min(MAX_ACCOUNTED_ERASURE_BATCH))),
                ],
            )
            .await?;
        let shells = rows
            .into_iter()
            .map(Shell::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let mut txn = TxnBuilder::new();
        let sweep = self.stage_sweep(&mut txn, &scope_id, &shells);
        let keys_at = txn.len();
        DecisionKeyRepo::stage_destroy_for_scope(&mut txn, scope);
        let keys = keys_at..txn.len();
        // Pending Decisions must survive scope erasure until delivered.
        txn.push(Statement::with_params(
            "DELETE FROM decision_outbox WHERE scope_id = ?1 AND state IN ('appended', 'dead')",
            vec![Value::from(&scope_id)],
        ));
        let tombstones = stage_tombstones(&mut txn, scope, &scope_id, &shells, now)?;
        let queue = stage_embedding_queue_erasure(&mut txn, &scope_id, &shells, now)?;
        txn.push(Statement::with_params(
            ERASE_SCOPE_CLAIMS_SQL,
            vec![Value::from(&scope_id)],
        ));
        crate::graph_tables::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::recall_trace_table::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::ingest_tables::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::import_tables::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::webhook_tables::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::curation_tables::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::credential_repo::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::embedding_spend_table::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::embedding_pass_table::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::claims_repo::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::working_repo::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::query_capture::stage_scope_erasure(&mut txn, scope_id.as_str());
        crate::coordination_tables::stage_scope_erasure(&mut txn, scope_id.as_str());
        let blank = serde_json::to_string(&blank(scope)?).map_err(json_error)?;
        for (sql, with) in [
            (BLANK_TOMBSTONES_SQL, blank),
            (BLANK_RECEIPTS_SQL, unnamed(scope)),
        ] {
            txn.push(Statement::with_params(
                sql,
                vec![Value::from(&scope_id), Value::from(with)],
            ));
        }
        for statement in [
            FORGET_NOTICES_SQL,
            "DELETE FROM promotion WHERE scope_id = ?1",
            "DELETE FROM claim_relation WHERE scope_id = ?1",
            "DELETE FROM claim_retraction WHERE scope_id = ?1",
            "DELETE FROM claim_source WHERE scope_id = ?1",
            "DELETE FROM claim_admission WHERE scope_id = ?1",
            "DELETE FROM claim_proposal WHERE scope_id = ?1",
        ] {
            txn.push(Statement::with_params(
                statement,
                vec![Value::from(&scope_id)],
            ));
        }
        let mut statements = vec![Statement::with_params(
            "UPDATE erasure_receipt SET ready = CASE
                WHEN decision_id = $1 AND ready = 0 THEN 0 ELSE NULL END
             WHERE scope_id = $2 AND target = ''",
            vec![Value::from(operation), Value::from(&scope_id)],
        )];
        statements.extend(accounted_batch(
            txn,
            &scope_id,
            operation,
            now,
            &Counts {
                sweep,
                keys,
                queue,
                tombstones,
                marked: None,
            },
        ));
        // Recheck at commit, including captures arriving after the batch read.
        statements.push(Statement::with_params(
            "UPDATE erasure_receipt SET ready = 1
             WHERE scope_id = ?1 AND target = '' AND decision_id = ?2
             AND NOT EXISTS (SELECT 1 FROM memory WHERE scope_id = ?1 AND status <> 'erased')
             AND NOT EXISTS (SELECT 1 FROM claim_history WHERE scope_id = ?1 AND erased = 0)
             AND NOT EXISTS (SELECT 1 FROM decision_key WHERE scope_id = ?1)",
            vec![Value::from(&scope_id), Value::from(operation)],
        ));
        let ready_at = statements.len() - 1;
        statements.push(ScopeRepo::blank_when_erased(&scope_id, operation));
        self.inject_journal_failure(&mut statements);
        let results = store.txn(statements).await?;
        Ok(results
            .get(ready_at)
            .is_some_and(|ready| ready.rows_affected == 1))
    }

    pub(crate) async fn journal(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        operation: &str,
    ) -> Result<JournalRow, Error> {
        let rows: Vec<JournalRow> = store
            .query_consistent(
                JOURNAL_READ_SQL,
                vec![Value::from(scope), Value::from(operation)],
            )
            .await?;
        rows.into_iter()
            .next()
            .ok_or_else(|| Error::Integrity("missing erasure totals".into()))
    }

    pub(crate) async fn receipt(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        target: &str,
    ) -> Result<Option<Receipt>, Error> {
        let rows: Vec<Receipt> = store
            .query_consistent(
                "SELECT decision_id, decision, ready, delivered FROM erasure_receipt
             WHERE scope_id = $1 AND target = $2",
                vec![Value::from(scope), Value::from(target)],
            )
            .await?;
        Ok(rows.into_iter().next())
    }

    pub(crate) async fn required_receipt(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        target: &str,
    ) -> Result<Receipt, Error> {
        self.receipt(store, scope, target)
            .await?
            .ok_or_else(|| Error::Integrity("committed erasure has no durable receipt".into()))
    }

    async fn deliver_memory(
        &self,
        store: &StoreHandle,
        _ledger: &Ledger,
        scope: &ScopeId,
        target: &str,
        receipt: Receipt,
        now: UnixSeconds,
    ) -> Result<Erased, Error> {
        let totals = self.journal(store, scope, &receipt.decision_id).await?;
        let decision = self
            .deliver(store, scope, target, &receipt, &totals, now)
            .await?;
        let value = serde_json::to_value(&decision).map_err(json_error)?;
        let cascaded_value = value
            .get("payload")
            .and_then(|payload| payload.get("cascaded"))
            .cloned()
            .ok_or_else(|| Error::Integrity("erasure receipt has no cascade list".into()))?;
        let cascaded = serde_json::from_value(cascaded_value).map_err(json_error)?;
        Ok(Erased {
            memory: MemoryId::parse(target).map_err(|e| Error::Integrity(e.to_string()))?,
            removed_derivatives: nonnegative(totals.derivatives),
            keys_destroyed: nonnegative(totals.keys_destroyed),
            marked: nonnegative(totals.marked),
            cascaded,
            decision: decision.id,
        })
    }

    /// Hand the recorded receipt to the outbox and acknowledge it atomically.
    /// Delivery to the chain is retried by the outbox using append_once.
    pub(crate) async fn deliver(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        target: &str,
        receipt: &Receipt,
        totals: &JournalRow,
        now: UnixSeconds,
    ) -> Result<Decision, Error> {
        if receipt.ready != 1 {
            return Err(Error::Conflict("erasure is still draining".into()));
        }
        let decision = final_decision(target, receipt, totals)?;
        if receipt.delivered == 0 {
            store
                .txn(vec![
                    DecisionOutbox::stage_receipt(scope, &decision, now)?,
                    Statement::with_params(
                        "UPDATE erasure_receipt SET delivered = 1
                         WHERE scope_id = $1 AND target = $2 AND decision_id = $3",
                        vec![
                            Value::from(scope),
                            Value::from(target),
                            Value::from(receipt.decision_id.clone()),
                        ],
                    ),
                ])
                .await?;
        }
        #[cfg(test)]
        if self.fault == Some(Fault::AfterHandoff) {
            return Err(Error::Integrity(
                "injected failure after outbox hand-off".into(),
            ));
        }
        Ok(decision)
    }

    fn inject_journal_failure(&self, _statements: &mut Vec<Statement>) {
        #[cfg(test)]
        if self.fault == Some(Fault::Journal) {
            _statements.push(Statement::new(
                "INSERT INTO missing_erasure_fault_table VALUES (1)",
            ));
        }
    }

    pub(crate) fn after_commit(&self) -> Result<(), Error> {
        #[cfg(test)]
        if self.fault == Some(Fault::AfterCommit) {
            return Err(Error::Integrity(
                "injected failure after destructive commit".into(),
            ));
        }
        Ok(())
    }

    /// Stage one `DELETE` per swept table per memory, and report their span
    /// in the batch so their row counts can be added up afterwards.
    fn stage_sweep(
        &self,
        txn: &mut TxnBuilder,
        scope: &ScopeId,
        shells: &[Shell],
    ) -> core::ops::Range<usize> {
        // Spec 016 B-5: subtract the postings from `token_df` while they still
        // exist, so no frequency row counts an erased chunk or keeps a token
        // only the erased memory held. Outside the counted span: these touch
        // aggregate rows, not the memory's own derivatives.
        for shell in shells {
            crate::text_postings::stage_uncount_memory(
                txn,
                scope.as_str(),
                &shell.id.to_string(),
                None,
            );
        }
        let start = txn.len();
        for derivative in &self.derivatives {
            for shell in shells {
                txn.push(Statement::with_params(
                    format!(
                        "DELETE FROM {} WHERE {} = $1 AND {} = $2",
                        derivative.table, derivative.scope_column, derivative.memory_column
                    ),
                    vec![Value::from(scope), Value::from(shell.id.to_string())],
                ));
            }
        }
        let swept = start..txn.len();
        // Spec 017 FR-006: outside the counted span, like the uncount above.
        crate::graph_tables::stage_origin_erased(txn, scope.as_str());
        swept
    }

    /// The columns a tombstone needs, for a memory that is not one yet.
    async fn shell(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        id: MemoryId,
    ) -> Result<Option<Shell>, Error> {
        let rows: Vec<ShellRow> = store
            .query_consistent(
                SHELL_SQL,
                vec![Value::from(scope), Value::from(id.to_string())],
            )
            .await?;
        rows.into_iter().next().map(Shell::try_from).transpose()
    }

    /// The parts the atomizer made of `id` or of a memory of `also`, the parts
    /// of those (D-28), and
    /// at most one more than one erasure may remove (D-19).
    async fn parts_of(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        id: MemoryId,
        also: &[MemoryId],
    ) -> Result<Vec<MemoryId>, Error> {
        let whole: Vec<String> = core::iter::once(&id)
            .chain(also)
            .map(ToString::to_string)
            .collect();
        let rows: Vec<IdRow> = store
            .query_consistent(
                PARTS_SQL,
                vec![
                    Value::from(scope),
                    Value::from(serde_json::to_string(&whole).map_err(json_error)?),
                    Value::from(ATOMIZER),
                    Value::Integer((whole.len() + MAX_CASCADE_MEMORIES) as i64),
                ],
            )
            .await?;
        ids(rows)
    }

    /// The memories derived from `id`, in this scope (B-8), and at most one
    /// more than a cascade may erase (D-19).
    async fn derived_of(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        id: MemoryId,
    ) -> Result<Vec<MemoryId>, Error> {
        let rows: Vec<IdRow> = store
            .query_consistent(
                DERIVED_SQL,
                vec![
                    Value::from(scope),
                    Value::from(id.to_string()),
                    Value::Integer(MAX_CASCADE_MEMORIES as i64),
                ],
            )
            .await?;
        ids(rows)
    }
}

fn ids(rows: Vec<IdRow>) -> Result<Vec<MemoryId>, Error> {
    rows.into_iter()
        .map(|row| {
            MemoryId::parse(&row.id).map_err(|error| {
                Error::Integrity(format!(
                    "a derivation row holds an id that is not a memory id: {error}"
                ))
            })
        })
        .collect()
}

fn stage_embedding_queue_erasure(
    txn: &mut TxnBuilder,
    scope_id: &ScopeId,
    shells: &[Shell],
    now: UnixSeconds,
) -> Result<core::ops::Range<usize>, Error> {
    let keys = shells
        .iter()
        .map(|shell| ReceiptKey::new(scope_id.as_str(), EMBEDDING_NAMESPACE, shell.id.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let start = txn.len();
    for key in &keys {
        let digest = key.key_digest();
        txn.push(Statement::with_params(
            "DELETE FROM rahi_processing_attempt WHERE key_digest = ?1",
            vec![Value::from(digest.clone())],
        ));
        txn.push(Statement::with_params(
            "DELETE FROM rahi_processing WHERE key_digest = ?1",
            vec![Value::from(digest)],
        ));
    }
    let queue = start..txn.len();
    for key in keys {
        Receipts::stage_erasure(txn, &EraseScope::Identity(key), now);
    }
    Ok(queue)
}

/// Hand at most `limit` finished but undelivered receipts to the outbox, and
/// return how many were damaged.
///
/// A receipt commits with the destruction it records. A host that commits a
/// staged erasure, or a process that stops before its own hand-off, leaves it
/// ready and undelivered, and the outbox drain is what recovers it (053 B-12).
/// Like the drain this crosses scopes; every write names the receipt's own.
///
/// A receipt that is damaged, or whose totals are, becomes a dead outbox row,
/// as an undecodable Decision does: health counts it, `last_error` names the cause, and it is not read
/// again, so it cannot hold back the receipts after it.
///
/// # Errors
///
/// Store failures, which end the pass and leave the rest for the next one.
pub(crate) async fn hand_off_ready(
    store: &StoreHandle,
    now: UnixSeconds,
    limit: u32,
) -> Result<u64, Error> {
    let rows: Vec<Undelivered> = store
        .query_consistent(
            "SELECT scope_id, target, decision_id, decision FROM erasure_receipt AS receipt
             WHERE ready = 1 AND delivered = 0 AND NOT EXISTS (
                 SELECT 1 FROM decision_outbox
                 WHERE decision_outbox.scope_id = receipt.scope_id
                   AND decision_outbox.decision_id = receipt.decision_id)
             ORDER BY scope_id, target LIMIT ?1",
            vec![Value::Integer(i64::from(limit))],
        )
        .await?;
    let eraser = Eraser::new();
    let mut damaged = 0;
    for row in rows {
        let scope = ScopeId::stored(row.scope_id);
        let totals = eraser.journal(store, &scope, &row.decision_id).await?;
        let receipt = Receipt {
            decision_id: row.decision_id,
            decision: row.decision,
            ready: 1,
            delivered: 0,
        };
        if final_decision(&row.target, &receipt, &totals).is_ok() {
            eraser
                .deliver(store, &scope, &row.target, &receipt, &totals, now)
                .await?;
            continue;
        }
        store
            .txn(vec![DecisionOutbox::stage_dead(
                &scope,
                &receipt.decision_id,
                &receipt.decision,
                "erasure_receipt_undecodable",
                now,
            )])
            .await?;
        damaged += 1;
    }
    Ok(damaged)
}

/// The Decision a finished receipt records, with its journal totals.
fn final_decision(target: &str, receipt: &Receipt, totals: &JournalRow) -> Result<Decision, Error> {
    if totals.damaged > 0 {
        return Err(Error::Integrity("erasure totals are not integers".into()));
    }
    let mut value: serde_json::Value =
        serde_json::from_str(&receipt.decision).map_err(json_error)?;
    // Such a run keeps its counts in the Decision itself (B-12).
    if target == crate::reconcile::RECONCILE_TARGET {
        return serde_json::from_value(value).map_err(json_error);
    }
    let payload = value
        .get_mut("payload")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| Error::Integrity("erasure receipt payload is not an object".into()))?;
    payload.insert("derivatives_removed".into(), totals.derivatives.into());
    payload.insert("keys_destroyed".into(), totals.keys_destroyed.into());
    if target.is_empty() {
        payload.insert("memories".into(), totals.memories.into());
        payload.insert("batches".into(), totals.batches.into());
    } else {
        payload.insert("derivatives_marked".into(), totals.marked.into());
    }
    serde_json::from_value(value).map_err(json_error)
}

/// Ranges refer to the original destructive transaction, before accounting
/// statements are interleaved. changes() is captured immediately after each
/// mutation, in the same SQLite transaction, including zero-row overlaps.
struct Counts {
    sweep: core::ops::Range<usize>,
    keys: core::ops::Range<usize>,
    queue: core::ops::Range<usize>,
    tombstones: core::ops::Range<usize>,
    marked: Option<usize>,
}

fn accounted_batch(
    txn: TxnBuilder,
    scope: &ScopeId,
    operation: &str,
    now: UnixSeconds,
    counts: &Counts,
) -> Vec<Statement> {
    let mut statements = vec![Statement::with_params(
        "INSERT INTO erasure_journal (scope_id, batch, memories, derivatives, at, operation)
         VALUES (?1, (SELECT COALESCE(MAX(batch), -1) + 1 FROM erasure_journal
             WHERE scope_id = ?1), 0, 0, ?2, ?3)",
        vec![
            Value::from(scope),
            Value::Integer(seconds_to_sql(now)),
            Value::from(operation),
        ],
    )];
    for (index, statement) in txn.into_statements().into_iter().enumerate() {
        statements.push(statement);
        let update = if counts.keys.contains(&index) {
            "keys_destroyed = keys_destroyed + changes(), derivatives = derivatives + changes()"
        } else if counts.sweep.contains(&index) || counts.queue.contains(&index) {
            "derivatives = derivatives + changes()"
        } else if counts.tombstones.contains(&index) {
            "memories = memories + changes()"
        } else if counts.marked == Some(index) {
            "marked = marked + changes()"
        } else {
            continue;
        };
        statements.push(Statement::with_params(
            format!(
                "UPDATE erasure_journal SET {update} WHERE scope_id = ?1 AND operation = ?2
             AND batch = (SELECT MAX(batch) FROM erasure_journal WHERE scope_id = ?1)"
            ),
            vec![Value::from(scope), Value::from(operation)],
        ));
    }
    statements.push(Statement::with_params(
        "DELETE FROM erasure_journal WHERE scope_id = $1 AND operation = $2
         AND memories = 0 AND derivatives = 0 AND marked = 0",
        vec![Value::from(scope), Value::from(operation)],
    ));
    statements
}

fn receipt_insert(scope: &ScopeId, target: &str, decision: &Decision) -> Result<Statement, Error> {
    Ok(Statement::with_params(
        "INSERT INTO erasure_receipt (scope_id, target, decision_id, decision)
         VALUES (?1,?2,?3, CASE WHEN ?2 = '' OR EXISTS
             (SELECT 1 FROM memory WHERE scope_id = ?1 AND id = ?2 AND status <> 'erased')
             THEN ?4 ELSE NULL END)",
        vec![
            Value::from(scope),
            Value::from(target),
            Value::from(decision.id.as_str()),
            Value::from(serde_json::to_string(decision).map_err(json_error)?),
        ],
    ))
}

pub(crate) fn json_error(error: serde_json::Error) -> Error {
    Error::Integrity(error.to_string())
}
pub(crate) fn nonnegative(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// The lease key a scope's erasure serialises on.
///
/// Per scope rather than global: two subjects' erasures have nothing to say
/// to each other, and one global lease would make forgetting a queue.
#[must_use]
pub fn erasure_lease_key(scope: &ScopeId) -> String {
    format!("aicortex.erasure.{scope}")
}

/// The few columns an erasure needs from a row it is about to empty.
///
/// Read instead of the whole record on purpose: building the tombstone needs
/// the id, the kind and the status (so the counters move off the right
/// bucket) and the creation time, and nothing else. Decoding the body in
/// order to throw it away would put the content through this process for no
/// reason at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shell {
    id: MemoryId,
    kind: MemoryKind,
    status: Status,
    created: UnixSeconds,
}

impl TryFrom<ShellRow> for Shell {
    type Error = Error;

    fn try_from(row: ShellRow) -> Result<Self, Error> {
        let id = MemoryId::parse(&row.id).map_err(|error| {
            Error::Integrity(format!(
                "memory holds an id that is not a memory id: {error}"
            ))
        })?;
        let kind = MemoryKind::all()
            .into_iter()
            .find(|kind| kind.label() == row.kind)
            .ok_or_else(|| {
                Error::Integrity(format!("memory holds an unknown kind {}", row.kind))
            })?;
        // The status column holds the discriminant, and `Superseded` names a
        // successor the counter bucket does not distinguish. Only the bucket
        // is needed here, and a tombstoned row's successor is cleared anyway.
        let status = match row.status.as_str() {
            "active" => Status::Active,
            "quarantined" => Status::Quarantined,
            "superseded" => Status::Superseded(id),
            "expired" => Status::Expired,
            "erased" => Status::Erased,
            other => {
                return Err(Error::Integrity(format!(
                    "memory holds an unknown status {other}"
                )));
            }
        };
        let created = u64::try_from(row.created)
            .map_err(|_| Error::Integrity("memory holds a negative created time".to_owned()))?;
        Ok(Self {
            id,
            kind,
            status,
            created: UnixSeconds::new(created),
        })
    }
}

/// Stage counter moves from current rows, then their guarded tombstones.
///
/// The two are staged in two passes rather than interleaved so that the
/// tombstone statements are a contiguous span of the batch, and the number of
/// memories a batch actually erased is the sum of that span's row counts. A
/// caller that had to know how many statements one shell contributes in order
/// to read its own result would break the first time a counter moved.
///
/// Returns the span the tombstone updates occupy.
fn stage_tombstones(
    txn: &mut TxnBuilder,
    scope: &Scope,
    scope_id: &ScopeId,
    shells: &[Shell],
    now: UnixSeconds,
) -> Result<core::ops::Range<usize>, Error> {
    for shell in shells {
        for sql in [DECREMENT_SQL, INCREMENT_ERASED_SQL] {
            txn.push(Statement::with_params(
                sql,
                vec![Value::from(scope_id), Value::from(shell.id.to_string())],
            ));
        }
    }
    let start = txn.len();
    for shell in shells {
        let record = serde_json::to_string(&tombstone(scope, shell, now)?).map_err(|error| {
            Error::Validation(format!(
                "the tombstone for {} does not serialize: {error}",
                shell.id
            ))
        })?;
        txn.push(Statement::with_params(
            TOMBSTONE_SQL,
            vec![
                Value::Integer(seconds_to_sql(now)),
                Value::from(record),
                Value::from(scope_id),
                Value::from(shell.id.to_string()),
            ],
        ));
    }
    Ok(start..txn.len())
}

/// The scope as an erasure's Decision names it: whose, and of which kind
/// (D-24).
fn unnamed(scope: &Scope) -> String {
    format!("{}/{}", scope.owner.as_str(), scope.kind.label())
}

/// A scope of the same kind that names nobody and nothing (D-24).
pub(crate) fn blank(scope: &Scope) -> Result<Scope, Error> {
    let illegal = |error| Error::Integrity(format!("the blank scope is illegal: {error}"));
    let kind = match &scope.kind {
        ScopeKind::Personal => ScopeKind::Personal,
        ScopeKind::Project { .. } => ScopeKind::Project {
            project: ProjectKey::new(ERASED).map_err(illegal)?,
        },
        ScopeKind::Shared { .. } => ScopeKind::Shared {
            share: ShareKey::new(ERASED).map_err(illegal)?,
        },
        ScopeKind::Working { .. } => ScopeKind::Working {
            work: WorkKey::new(ERASED).map_err(illegal)?,
        },
    };
    Ok(Scope {
        owner: Sub::new(ERASED),
        kind,
    })
}

/// The record that replaces an erased memory's own (B-7, D-1).
///
/// Everything that says anything about the subject is gone: the body, the
/// title, the media references, the actor, where it came from, and how much
/// it mattered. What is left is what a dangling reference needs in order to
/// resolve to something honest: the id, the scope, the kind, when it was
/// created, and that it was erased.
///
/// The successor of a superseded row is not carried across. The record is the
/// source of truth for what a memory is (012 D-3) and [`Status::Erased`] has
/// no successor to name; a column that still pointed at one while the record
/// said otherwise would be exactly the disagreement that projection rule
/// exists to prevent.
fn tombstone(scope: &Scope, shell: &Shell, now: UnixSeconds) -> Result<Memory, Error> {
    let source = SourceSystem::new(ERASED)
        .map_err(|error| Error::Integrity(format!("the tombstone source is illegal: {error}")))?;
    let actor = ActorId::new(ERASED)
        .map_err(|error| Error::Integrity(format!("the tombstone actor is illegal: {error}")))?;
    let importance = Importance::new(0.0, shell.created, 0)
        .map_err(|error| Error::Integrity(format!("the tombstone weight is illegal: {error}")))?;
    let mut memory = Memory::new(MemoryParts {
        id: shell.id,
        scope: scope.clone(),
        kind: shell.kind,
        body: MemoryBody::text(""),
        actor: Actor::system(actor),
        provenance: Provenance::captured(SourceRef::new(source), shell.created, shell.created),
        trust: TrustClass::Assertion,
        importance,
        created: shell.created,
    });
    memory.status = Status::Erased;
    memory.updated = now;
    Ok(memory)
}

/// Add up the rows a contiguous span of the batch affected.
#[cfg(test)]
fn span_rows(results: &[ExecuteResult], span: core::ops::Range<usize>) -> u64 {
    results
        .get(span)
        .unwrap_or_default()
        .iter()
        .fold(0_u64, |total, row| total.saturating_add(row.rows_affected))
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::{Counters, EmbeddingTarget, Lifecycle, MemoryRepo, StatusFilter};
    use test_support as common;

    /// Tables with a `scope_id` that [`SCOPE_HAS_WORK_SQL`] leaves out.
    const NOT_WORK: &[&str] = &[
        // Exist only beside a live memory.
        "chunk",
        "chunk_token",
        // Exist only beside a claim.
        "claim_relation",
        "claim_source",
        // A counter.
        "claim_tx_counter",
        // Exists only beside an entity.
        "contradiction",
        // Exist only beside the scope's coordination head, which every write to
        // them needs (045 D-24).
        "coordination_cursor",
        "coordination_delivery",
        "coordination_dependency",
        "coordination_event",
        "coordination_finding",
        "coordination_history",
        "coordination_object",
        "coordination_request",
        "coordination_settlement",
        // Exist only beside a curation run.
        "curation_action",
        "curation_held_plan",
        // Holds no content, and is kept until it is delivered.
        "decision_outbox",
        // Outlives its memory by design (024): it names the erasure itself.
        "decision_ref",
        // Exist only beside a live memory or an entity.
        "edge",
        "edge_source",
        "embedding",
        "entity_alias",
        "entity_merge",
        // The record of the erasure.
        "erasure_journal",
        "erasure_receipt",
        "extraction",
        // Deleted with the digest key it references.
        "gate_override",
        // Holds no content and no id: digests that keep an erased memory from
        // being imported again (042 D-19).
        "import_erased",
        // Exist only beside an import run.
        "import_map",
        "import_note",
        // Exist only beside a live memory.
        "memory_derivation",
        "memory_source",
        "mention",
        "promotion",
        "provenance",
        // Exists only beside a captured query.
        "query_capture_result",
        // Exists only beside a trace, and goes with it.
        "recall_trace_memory",
        // Exists only beside a review item.
        "review_source",
        // The scope itself, and its counters.
        "scope",
        "scope_counter",
        "token_df",
        // Written in one transaction with the binding it references.
        "webhook_key",
    ];

    /// A table keyed by scope is either looked for before a finished erasure
    /// is replayed, or is named above with the reason it need not be.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_scoped_table_is_looked_for_or_excused() {
        let node = common::node().await;
        let tables: Vec<IdRow> = node
            .handle()
            .query_consistent(
                "SELECT m.name AS id FROM sqlite_master m JOIN pragma_table_info(m.name) c
                 WHERE m.type = 'table' AND c.name = 'scope_id' ORDER BY m.name",
                vec![],
            )
            .await
            .unwrap();
        let words: std::collections::BTreeSet<&str> =
            SCOPE_HAS_WORK_SQL.split_whitespace().collect();
        let missed: Vec<&str> = tables
            .iter()
            .map(|row| row.id.as_str())
            .filter(|table| !words.contains(table))
            .collect();
        assert_eq!(missed, NOT_WORK);
        node.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_receipt_reaches_the_outbox_without_revalidation() {
        let node = common::node().await;
        let scope = common::scope("alice");
        let memory = seed(&node, &scope, 0, true).await;
        let who = Authority::of(scope.owner.clone());
        let now = UnixSeconds::new(1_700_100_000);
        let eraser = Eraser {
            fault: Some(Fault::AfterCommit),
            ..Eraser::new()
        };
        let request = Erasure::new(&scope, memory.id, &who, now);
        assert!(
            eraser
                .erase(&node.handle(), &node.ledger, &request)
                .await
                .is_err()
        );
        node.handle().txn(vec![Statement::with_params(
            "UPDATE erasure_receipt SET decision = json_set(decision, '$.payload.reason_code', 'legacy_reason')
             WHERE scope_id = ?1 AND target = ?2",
            vec![Value::from(&ScopeId::of(&scope)), Value::from(memory.id.to_string())]
        )]).await.unwrap();
        let erased = Eraser::new()
            .erase(&node.handle(), &node.ledger, &request)
            .await
            .unwrap();
        assert_decision(&node, &erased.decision, 1, 4).await;
        let recorded = node
            .ledger
            .records()
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.decision().unwrap())
            .find(|d| d.id == erased.decision)
            .unwrap();
        assert_eq!(recorded.payload.as_value()["reason_code"], "legacy_reason");
        node.shutdown().await;
    }

    /// 053 B-12: a receipt that cannot be read back is reported as dead with
    /// its cause, once, and does not hold back the receipt after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_damaged_receipt_is_reported_and_holds_back_no_other() {
        let node = common::node().await;
        let scope = common::scope("alice");
        let who = Authority::of(scope.owner.clone());
        let now = UnixSeconds::new(1_700_100_000);
        for number in 0..3 {
            let memory = seed(&node, &scope, number, false).await;
            Eraser {
                fault: Some(Fault::AfterCommit),
                ..Eraser::new()
            }
            .erase(
                &node.handle(),
                &node.ledger,
                &Erasure::new(&scope, memory.id, &who, now),
            )
            .await
            .expect_err("stops after its commit");
        }
        node.handle()
            .txn(vec![
                Statement::new(
                    "UPDATE erasure_receipt SET decision = '{}'
                     WHERE target = (SELECT MIN(target) FROM erasure_receipt)",
                ),
                Statement::new(
                    "UPDATE erasure_journal SET derivatives = 'x' WHERE operation = (
                         SELECT decision_id FROM erasure_receipt ORDER BY target LIMIT 1 OFFSET 1)",
                ),
            ])
            .await
            .unwrap();

        // One receipt a pass, and the damaged ones are first in line: one
        // Decision that does not decode, and one count that is not a number.
        let mut reports = Vec::new();
        for _ in 0..4 {
            reports.push(
                DecisionOutbox::drain(&node.handle(), &node.ledger, now, 1)
                    .await
                    .unwrap(),
            );
        }
        let sum = |field: fn(&crate::DrainReport) -> u64| reports.iter().map(field).sum::<u64>();
        assert_eq!(
            (
                sum(|report| report.appended),
                sum(|report| report.retried),
                sum(|report| report.dead)
            ),
            (1, 0, 2)
        );
        let status = DecisionOutbox::status(&node.handle()).await.unwrap();
        assert_eq!((status.pending, status.dead), (0, 2));
        let named = "SELECT COUNT(*) AS count FROM decision_outbox
            WHERE state = 'dead' AND last_error = 'erasure_receipt_undecodable'";
        assert_eq!(common::count(&node, named, vec![]).await, 2);
        node.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scope_handoff_keeps_pending_decisions_and_removes_finished_rows() {
        let node = common::node().await;
        let scope = common::scope("alice");
        let now = UnixSeconds::new(1_700_100_000);
        for (id, state) in [
            ("pending", "pending"),
            ("appended", "appended"),
            ("dead", "dead"),
        ] {
            let decision = Decision::new(
                DecisionId::new(id),
                DecisionKind::new(KIND_ERASE),
                scope.owner.clone(),
                Outcome::Allow,
                "receipt fixture",
            );
            node.handle()
                .txn(vec![
                    DecisionOutbox::stage_receipt(&ScopeId::of(&scope), &decision, now).unwrap(),
                    Statement::with_params(
                        "UPDATE decision_outbox SET state = ?1 WHERE decision_id = ?2",
                        vec![Value::from(state), Value::from(id)],
                    ),
                ])
                .await
                .unwrap();
        }
        let who = Authority::of(scope.owner.clone());
        let result = Eraser::new()
            .erase_scope(&node.handle(), &node.ledger, &scope, &who, 2, now)
            .await
            .unwrap();
        assert_eq!(
            common::count(
                &node,
                "SELECT COUNT(*) AS count FROM decision_outbox WHERE scope_id = ?1",
                vec![Value::from(&ScopeId::of(&scope))]
            )
            .await,
            2
        );
        assert_eq!(
            DecisionOutbox::status(&node.handle())
                .await
                .unwrap()
                .pending,
            2
        );
        assert_eq!(
            DecisionOutbox::drain(&node.handle(), &node.ledger, now, 100)
                .await
                .unwrap()
                .appended,
            2
        );
        assert_decision(&node, &result.decision, 0, 0).await;
        node.shutdown().await;
    }

    // Force the read/read/commit/commit interleaving of overlapping erasers.
    // A timing-based concurrent test could pass without ever hitting it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlapping_batches_move_each_counter_once_and_keep_the_first_tombstone() {
        let node = common::node().await;
        let alice = common::scope("alice");
        let bob = common::scope("bob");
        let eraser = Eraser::new();
        let scope_id = ScopeId::of(&alice);
        let mut shells = Vec::new();
        for (scope, body) in [(&alice, "first"), (&alice, "second"), (&bob, "other scope")] {
            let memory = common::memory(scope, body, 1_700_000_000);
            let mut txn = TxnBuilder::new();
            MemoryRepo::new()
                .insert(
                    &mut txn,
                    &common::admit(&memory),
                    &memory.provenance,
                    &EmbeddingTarget::observe(&node.handle()).await.unwrap(),
                    &common::work(&memory),
                )
                .unwrap();
            node.handle().txn(txn.into_statements()).await.unwrap();
            if scope == &alice {
                shells.push(
                    eraser
                        .shell(&node.handle(), &scope_id, memory.id)
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
        }
        let mut first = TxnBuilder::new();
        let first_span = stage_tombstones(
            &mut first,
            &alice,
            &scope_id,
            &shells,
            UnixSeconds::new(1_700_100_000),
        )
        .unwrap();
        let mut second = TxnBuilder::new();
        let second_span = stage_tombstones(
            &mut second,
            &alice,
            &scope_id,
            &shells,
            UnixSeconds::new(1_700_200_000),
        )
        .unwrap();
        let committed = node.handle().txn(first.into_statements()).await.unwrap();
        assert_eq!(span_rows(&committed, first_span), 2);
        let repeated = node.handle().txn(second.into_statements()).await.unwrap();
        assert_eq!(span_rows(&repeated, second_span), 0);
        let stats = Counters::stats(&node.handle(), &alice).await.unwrap();
        assert_eq!(stats.total, 2);
        assert_eq!(stats.by_status.get(StatusFilter::Erased.label()), Some(&2));
        assert_eq!(stats.by_status.get(StatusFilter::Active.label()), Some(&0));
        let other = Counters::stats(&node.handle(), &bob).await.unwrap();
        assert_eq!(other.total, 1);
        assert_eq!(other.by_status.get(StatusFilter::Active.label()), Some(&1));
        for shell in shells {
            let row = MemoryRepo::new()
                .get(&node.handle(), &alice, shell.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.updated, UnixSeconds::new(1_700_100_000));
            assert_eq!(row.status, Status::Erased);
        }
        node.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn erasure_moves_the_current_counter_when_expiry_commits_after_the_shell_read() {
        let node = common::node().await;
        let alice = common::scope("alice");
        let scope_id = ScopeId::of(&alice);
        let memory = common::memory(&alice, "expires before erasure commits", 1_700_000_000);
        let now = UnixSeconds::new(1_700_100_000);
        let mut txn = TxnBuilder::new();
        MemoryRepo::new()
            .insert(
                &mut txn,
                &common::admit(&memory),
                &memory.provenance,
                &EmbeddingTarget::observe(&node.handle()).await.unwrap(),
                &common::work(&memory),
            )
            .unwrap();
        Lifecycle::set_valid_until(&mut txn, &alice, memory.id, Some(now));
        node.handle().txn(txn.into_statements()).await.unwrap();
        let shell = Eraser::new()
            .shell(&node.handle(), &scope_id, memory.id)
            .await
            .unwrap()
            .unwrap();
        let mut erase = TxnBuilder::new();
        stage_tombstones(&mut erase, &alice, &scope_id, &[shell], now).unwrap();
        assert_eq!(
            Lifecycle::new()
                .expire_due(&node.handle(), &alice, now, 10)
                .await
                .unwrap()
                .memories,
            1
        );
        node.handle().txn(erase.into_statements()).await.unwrap();
        let stats = Counters::stats(&node.handle(), &alice).await.unwrap();
        assert_eq!(stats.total, 1);
        assert_eq!(stats.by_status.get(StatusFilter::Active.label()), Some(&0));
        assert_eq!(stats.by_status.get(StatusFilter::Expired.label()), Some(&0));
        assert_eq!(stats.by_status.get(StatusFilter::Erased.label()), Some(&1));
        node.shutdown().await;
    }

    /// 049 B-8: an interrupted scope erasure leaves the queued work of the
    /// memories it has not reached marked, and the rerun removes the rest.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_scope_batch_keeps_the_pass_markers_of_memories_it_has_not_reached() {
        let node = common::node().await;
        let store = node.handle();
        let scope = common::scope("alice");
        let scope_id = ScopeId::of(&scope);
        let revision_two = crate::ActiveEmbedding {
            model_id: "test-local".to_owned(),
            revision: 2,
        };
        let mut txn = TxnBuilder::new();
        for number in 0..3 {
            let memory = seed(&node, &scope, number, false).await;
            crate::stage_pass_marker(&mut txn, scope_id.as_str(), memory.id, &revision_two)
                .unwrap();
        }
        store.txn(txn.into_statements()).await.unwrap();

        let who = Authority::of(scope.owner.clone());
        let now = UnixSeconds::new(1_700_100_000);
        let interrupted = Eraser {
            fault: Some(Fault::AfterCommit),
            ..Eraser::new()
        };
        interrupted
            .erase_scope(&store, &node.ledger, &scope, &who, 1, now)
            .await
            .expect_err("the erasure stops after its first batch");
        let markers = "SELECT COUNT(*) AS count FROM embedding_pass_marker WHERE scope_id = ?1";
        let of_live = "SELECT COUNT(*) AS count FROM embedding_pass_marker AS marker
            JOIN memory ON memory.scope_id = marker.scope_id AND memory.id = marker.memory_id
            WHERE marker.scope_id = ?1 AND memory.status <> 'erased'";
        let id = || vec![Value::from(&scope_id)];
        assert_eq!(common::count(&node, markers, id()).await, 2);
        assert_eq!(common::count(&node, of_live, id()).await, 2);

        Eraser::new()
            .erase_scope(&store, &node.ledger, &scope, &who, 1, now)
            .await
            .expect("the erasure finishes");
        assert_eq!(common::count(&node, markers, id()).await, 0);
        node.shutdown().await;
    }

    async fn seed(node: &common::Node, scope: &Scope, number: usize, with_key: bool) -> Memory {
        let memory = common::memory(
            scope,
            &format!("durable erasure fixture {number}"),
            1_700_000_000,
        );
        let mut txn = TxnBuilder::new();
        MemoryRepo::new()
            .insert(
                &mut txn,
                &common::admit(&memory),
                &memory.provenance,
                &EmbeddingTarget::observe(&node.handle()).await.unwrap(),
                &common::work(&memory),
            )
            .unwrap();
        if with_key {
            DecisionKeyRepo::stage(
                &mut txn,
                scope,
                &crate::DecisionKey::mint().unwrap(),
                Some(memory.id),
                memory.created,
            );
        }
        node.handle().txn(txn.into_statements()).await.unwrap();
        memory
    }

    async fn block_handoff(node: &common::Node) {
        node.handle()
            .txn(vec![Statement::new(
                "CREATE TRIGGER fail_erasure_handoff BEFORE UPDATE OF delivered ON erasure_receipt
             BEGIN SELECT RAISE(ABORT, 'injected hand-off failure'); END",
            )])
            .await
            .unwrap();
    }

    async fn unblock_handoff(node: &common::Node) {
        node.handle()
            .txn(vec![Statement::new(
                "DROP TRIGGER IF EXISTS fail_erasure_handoff",
            )])
            .await
            .unwrap();
    }

    async fn assert_decision(node: &common::Node, id: &DecisionId, keys: u64, removed: u64) {
        DecisionOutbox::drain(
            &node.handle(),
            &node.ledger,
            UnixSeconds::new(1_700_400_000),
            100,
        )
        .await
        .unwrap();
        let decisions: Vec<_> = node
            .ledger
            .records()
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.decision().unwrap())
            .filter(|d| d.id == *id)
            .collect();
        assert_eq!(decisions.len(), 1);
        let value = serde_json::to_value(&decisions[0]).unwrap();
        assert_eq!(value["payload"]["keys_destroyed"], keys);
        assert_eq!(value["payload"]["derivatives_removed"], removed);
        assert!(!value.to_string().contains("durable erasure fixture"));
        node.ledger.verify().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    // B-7 across sealing and reopen. Under rahi 0.1.0 the retry appended a
    // second copy of the archived Decision (014 Status 2026-09-17); rahi
    // 0.2.0's lifetime-idempotent append (rahi 042) answers the retry with the
    // original record, so exactly one copy exists (014 D-13).
    async fn archived_retry_appends_one_copy_after_reopen() {
        use rahi_ledger::{Archive, Depth, FsArchive, SealPolicy, Segment};

        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let mut node = common::node().await;
            let archive_dir = tempfile::tempdir().unwrap();
            let archive = FsArchive::open(archive_dir.path()).unwrap();
            let scope = common::scope("alice");
            let memory = seed(&node, &scope, 0, true).await;
            let who = Authority::of(scope.owner.clone());
            let now = UnixSeconds::new(1_700_100_000);
            let eraser = Eraser {
                fault: Some(Fault::AfterHandoff),
                ..Eraser::new()
            };
            assert!(
                eraser
                    .erase(
                        &node.handle(),
                        &node.ledger,
                        &Erasure::new(&scope, memory.id, &who, now)
                    )
                    .await
                    .is_err()
            );
            let receipt = eraser
                .required_receipt(&node.handle(), &ScopeId::of(&scope), &memory.id.to_string())
                .await
                .unwrap();
            assert_eq!(receipt.delivered, 1);
            node.handle().txn(vec![Statement::new(
                "CREATE TRIGGER fail_outbox_ack BEFORE UPDATE OF state ON decision_outbox
                 WHEN NEW.state = 'appended' BEGIN SELECT RAISE(ABORT, 'lost acknowledgement'); END"
            )]).await.unwrap();
            assert!(DecisionOutbox::drain(&node.handle(), &node.ledger, now, 100).await.is_err());
            node.handle().txn(vec![Statement::new("DROP TRIGGER fail_outbox_ack")]).await.unwrap();
            assert_decision(&node, &DecisionId::new(&receipt.decision_id), 1, 4).await;
            node.handle().txn(vec![Statement::with_params(
                "UPDATE decision_outbox SET state = 'pending', appended = NULL WHERE decision_id = ?1",
                vec![Value::from(receipt.decision_id.clone())]
            )]).await.unwrap();
            node.ledger
                .append(Decision::new(
                    DecisionId::new("archive-fixture-tail"),
                    DecisionKind::new("fixture"),
                    scope.owner.clone(),
                    Outcome::Allow,
                    "keep a resident head",
                ))
                .await
                .unwrap();
            let header = node
                .ledger
                .seal_if_needed(&archive, &SealPolicy::new(2, 2).unwrap())
                .await
                .unwrap()
                .unwrap();
            let segment = Segment::from_bytes(&archive.get(&header.key()).await.unwrap()).unwrap();
            segment.verify().unwrap();
            assert_eq!(segment.header, header);
            assert!(
                segment
                    .records
                    .iter()
                    .any(|r| r.decision().unwrap().id.as_str() == receipt.decision_id)
            );
            node.ledger
                .verify_chain(Depth::Full(&archive))
                .await
                .unwrap();
            node = node.reopen().await;
            let original = segment
                .records
                .iter()
                .map(|r| r.decision().unwrap())
                .find(|d| d.id.as_str() == receipt.decision_id)
                .unwrap();
            let different_authority = Authority::of(common::sub("retrying-operator"));
            assert!(
                !node.ledger.records().await.unwrap().iter().any(|r| r
                    .decision()
                    .unwrap()
                    .id
                    .as_str()
                    == receipt.decision_id)
            );
            let recovered = Eraser::new()
                .erase(
                    &node.handle(),
                    &node.ledger,
                    &Erasure::new(
                        &scope,
                        memory.id,
                        &different_authority,
                        UnixSeconds::new(1_700_200_000),
                    ),
                )
                .await
                .unwrap();
            DecisionOutbox::drain(&node.handle(), &node.ledger, UnixSeconds::new(1_700_400_000), 100)
                .await.unwrap();
            assert_eq!(recovered.decision.as_str(), receipt.decision_id);
            assert_eq!(recovered.keys_destroyed, 1);
            assert_eq!(recovered.removed_derivatives, 4);
            assert_eq!(original.id, recovered.decision);
            assert!(
                !node
                    .ledger
                    .records()
                    .await
                    .unwrap()
                    .iter()
                    .any(|r| r.decision().unwrap().id == recovered.decision),
                "the retry appended a resident copy of an archived Decision"
            );
            let tombstone = MemoryRepo::new()
                .get(&node.handle(), &scope, memory.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(tombstone.status, Status::Erased);
            assert_eq!(tombstone.updated, now);
            assert_eq!(
                eraser
                    .required_receipt(&node.handle(), &ScopeId::of(&scope), &memory.id.to_string())
                    .await
                    .unwrap()
                    .delivered,
                1
            );
            node.ledger
                .verify_chain(Depth::Full(&archive))
                .await
                .unwrap();
            let copies = segment
                .records
                .iter()
                .chain(node.ledger.records().await.unwrap().iter())
                .filter(|r| r.decision().unwrap().id == recovered.decision)
                .count();
            node.shutdown().await;
            assert_eq!(copies, 1, "the retry duplicated an archived Decision");
        })
        .await
        .expect("the archived retry is bounded");
    }

    // Read only in a quiescent fixture. This composes chassis verification
    // APIs for evidence; it is deliberately not an application lookup or a
    // claim that these separate reads form a consistent snapshot.
    async fn diagnostic_history(
        ledger: &Ledger,
        archive: &rahi_ledger::FsArchive,
    ) -> Result<Vec<Decision>, Error> {
        use rahi_ledger::{Archive, Depth, Segment};
        ledger.verify_chain(Depth::Full(archive)).await?;
        let mut decisions = Vec::new();
        for header in ledger.segments().await? {
            let segment = Segment::from_bytes(&archive.get(&header.key()).await?)?;
            segment.verify()?;
            assert_eq!(segment.header, header);
            for record in segment.records {
                decisions.push(record.decision()?);
            }
        }
        for record in ledger.records().await? {
            decisions.push(record.decision()?);
        }
        Ok(decisions)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    // B-7 under a concurrent append and seal. Under rahi 0.1.0 the rival
    // append after a sealed first copy produced a second record at another
    // hash; the outbox uses lifetime-idempotent append_once, so both drains
    // succeed and history holds one copy (014 D-13).
    async fn concurrent_append_and_seal_keep_one_copy() {
        use rahi_ledger::{FsArchive, SealPolicy};
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let node = common::node().await;
            let archive_dir = tempfile::tempdir().unwrap();
            let archive = FsArchive::open(archive_dir.path()).unwrap();
            let filler = |id| {
                Decision::new(
                    DecisionId::new(id),
                    DecisionKind::new("fixture"),
                    common::sub("alice"),
                    Outcome::Allow,
                    "keep a resident head",
                )
            };
            node.ledger.append(filler("initial-tail")).await.unwrap();
            node.ledger
                .seal_if_needed(&archive, &SealPolicy::new(1, 1).unwrap())
                .await
                .unwrap()
                .unwrap();
            let decision = Decision::new(
                DecisionId::new("concurrent-erasure"),
                DecisionKind::new(KIND_ERASE),
                common::sub("alice"),
                Outcome::Allow,
                "diagnostic fixture",
            );
            let scope_id = ScopeId::of(&common::scope("alice"));
            let now = UnixSeconds::new(1_700_100_000);
            node.handle().txn(vec![DecisionOutbox::stage_receipt(&scope_id, &decision, now).unwrap()]).await.unwrap();
            let (looked_up, observed) = tokio::sync::oneshot::channel();
            let (resume, paused) = tokio::sync::oneshot::channel();
            let rival_ledger = node.ledger.clone();
            let rival_store = node.handle();
            let rival_archive = archive.clone();
            let rival_decision = decision.clone();
            let rival = tokio::spawn(async move {
                // Even a complete, verified negative read cannot reserve the id.
                assert!(
                    !diagnostic_history(&rival_ledger, &rival_archive)
                        .await
                        .unwrap()
                        .iter()
                        .any(|d| d.id == rival_decision.id)
                );
                looked_up.send(()).unwrap();
                paused.await.unwrap();
                DecisionOutbox::drain(&rival_store, &rival_ledger, now, 100).await.unwrap()
            });
            observed.await.unwrap();
            assert_eq!(DecisionOutbox::drain(&node.handle(), &node.ledger, now, 100).await.unwrap().appended, 1);
            node.handle().txn(vec![Statement::with_params(
                "UPDATE decision_outbox SET state = 'pending', appended = NULL WHERE decision_id = ?1",
                vec![Value::from(decision.id.as_str())]
            )]).await.unwrap();
            node.ledger.append(filler("final-tail")).await.unwrap();
            node.ledger
                .seal_if_needed(&archive, &SealPolicy::new(2, 2).unwrap())
                .await
                .unwrap()
                .unwrap();
            assert!(!node.ledger.records().await.unwrap().iter().any(|r| r.decision().unwrap().id == decision.id));
            resume.send(()).unwrap();
            assert_eq!(rival.await.unwrap().appended, 1);
            let copies: Vec<_> = diagnostic_history(&node.ledger, &archive)
                .await
                .unwrap()
                .into_iter()
                .filter(|d| d.id == decision.id)
                .collect();
            assert_eq!(
                copies.len(),
                1,
                "a concurrent append duplicated the Decision"
            );
            for mut copy in copies {
                copy.prev_hash = decision.prev_hash.clone();
                assert_eq!(copy, decision);
            }
            node.shutdown().await;
        })
        .await
        .expect("the concurrent append is bounded");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn single_receipt_survives_every_commit_and_handoff_boundary() {
        // None fails the receipt acknowledgement, rolling back the outbox insert.
        for fault in [
            Some(Fault::Journal),
            Some(Fault::AfterCommit),
            None,
            Some(Fault::AfterHandoff),
        ] {
            let mut node = common::node().await;
            let scope = common::scope("alice");
            let memory = seed(&node, &scope, 0, true).await;
            let who = Authority::of(scope.owner.clone());
            let now = UnixSeconds::new(1_700_100_000);
            if fault.is_none() {
                block_handoff(&node).await;
            }
            let eraser = Eraser {
                fault,
                ..Eraser::new()
            };
            assert!(
                eraser
                    .erase(
                        &node.handle(),
                        &node.ledger,
                        &Erasure::new(&scope, memory.id, &who, now)
                    )
                    .await
                    .is_err()
            );
            node = node.reopen().await;
            let row = MemoryRepo::new()
                .get(&node.handle(), &scope, memory.id)
                .await
                .unwrap()
                .unwrap();
            if fault == Some(Fault::Journal) {
                assert_eq!(row, memory, "journal failure rolls back destruction");
                assert!(
                    eraser
                        .receipt(&node.handle(), &ScopeId::of(&scope), &memory.id.to_string())
                        .await
                        .unwrap()
                        .is_none()
                );
                assert_eq!(
                    common::count(
                        &node,
                        "SELECT COUNT(*) AS count FROM decision_key WHERE scope_id = $1",
                        vec![Value::from(&ScopeId::of(&scope))]
                    )
                    .await,
                    1
                );
            } else {
                assert_eq!(row.status, Status::Erased);
                assert_eq!(row.updated, now);
            }
            if fault.is_none() {
                assert_eq!(
                    common::count(
                        &node,
                        "SELECT COUNT(*) AS count FROM decision_outbox WHERE scope_id = ?1",
                        vec![Value::from(&ScopeId::of(&scope))]
                    )
                    .await,
                    0
                );
            }
            unblock_handoff(&node).await;
            let retry_at = UnixSeconds::new(1_700_200_000);
            let recovered = Eraser::new()
                .erase(
                    &node.handle(),
                    &node.ledger,
                    &Erasure::new(&scope, memory.id, &who, retry_at),
                )
                .await
                .unwrap();
            assert_eq!(recovered.keys_destroyed, 1);
            assert_eq!(recovered.removed_derivatives, 4);
            assert_decision(&node, &recovered.decision, 1, 4).await;
            node = node.reopen().await;
            let repeated = Eraser::new()
                .erase(
                    &node.handle(),
                    &node.ledger,
                    &Erasure::new(&scope, memory.id, &who, UnixSeconds::new(1_700_300_000)),
                )
                .await
                .unwrap();
            assert_eq!(repeated, recovered);
            let tombstone = MemoryRepo::new()
                .get(&node.handle(), &scope, memory.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                tombstone.updated,
                if fault == Some(Fault::Journal) {
                    retry_at
                } else {
                    now
                }
            );
            let stats = Counters::stats(&node.handle(), &scope).await.unwrap();
            assert_eq!(stats.total, 1);
            assert_eq!(stats.by_status.get("erased"), Some(&1));
            assert_decision(&node, &recovered.decision, 1, 4).await;
            node.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scope_receipt_recovers_exact_app_snapshot_totals_at_every_boundary_including_key_only()
    {
        for count in [0, 5] {
            for fault in [
                Some(Fault::Journal),
                Some(Fault::AfterCommit),
                None,
                Some(Fault::AfterHandoff),
            ] {
                let mut node = common::node().await;
                let scope = common::scope("alice");
                let bob = common::scope("bob");
                seed(&node, &bob, 99, true).await;
                for number in 0..count {
                    seed(&node, &scope, number, true).await;
                }
                let mut txn = TxnBuilder::new();
                DecisionKeyRepo::stage(
                    &mut txn,
                    &scope,
                    &crate::DecisionKey::mint().unwrap(),
                    None,
                    UnixSeconds::new(1_700_000_000),
                );
                node.handle().txn(txn.into_statements()).await.unwrap();
                let who = Authority::of(scope.owner.clone());
                let now = UnixSeconds::new(1_700_100_000);
                if fault.is_none() {
                    block_handoff(&node).await;
                }
                let eraser = Eraser {
                    fault,
                    ..Eraser::new()
                };
                assert!(
                    eraser
                        .erase_scope(&node.handle(), &node.ledger, &scope, &who, 2, now)
                        .await
                        .is_err()
                );
                node = node.recover_app_snapshot().await;
                let scope_id = ScopeId::of(&scope);
                let receipt = eraser
                    .required_receipt(&node.handle(), &scope_id, "")
                    .await
                    .unwrap();
                let totals = eraser
                    .journal(&node.handle(), &scope_id, &receipt.decision_id)
                    .await
                    .unwrap();
                match fault {
                    Some(Fault::Journal) => {
                        assert_eq!(
                            (totals.batches, totals.memories, totals.keys_destroyed),
                            (0, 0, 0)
                        );
                        assert_eq!(
                            common::count(
                                &node,
                                "SELECT COUNT(*) AS count FROM decision_key WHERE scope_id = $1",
                                vec![Value::from(&scope_id)]
                            )
                            .await,
                            count as u64 + 1
                        );
                    }
                    Some(Fault::AfterCommit) => {
                        assert_eq!(totals.batches, 1);
                        assert_eq!(totals.memories, count.min(2) as i64);
                        assert_eq!(totals.keys_destroyed, count as i64 + 1);
                        assert_eq!(totals.derivatives, (count + 3 * count.min(2) + 1) as i64);
                    }
                    _ => assert_eq!(totals.memories, count as i64),
                }
                if fault.is_none() {
                    assert_eq!(
                        common::count(
                            &node,
                            "SELECT COUNT(*) AS count FROM decision_outbox WHERE scope_id = ?1",
                            vec![Value::from(&ScopeId::of(&scope))]
                        )
                        .await,
                        0
                    );
                }
                unblock_handoff(&node).await;
                let result = Eraser::new()
                    .erase_scope(
                        &node.handle(),
                        &node.ledger,
                        &scope,
                        &who,
                        2,
                        UnixSeconds::new(1_700_200_000),
                    )
                    .await
                    .unwrap();
                assert_eq!(result.memories, count as u64);
                assert_eq!(result.keys_destroyed, count as u64 + 1);
                assert_eq!(result.removed_derivatives, count as u64 * 4 + 1);
                assert_eq!(result.batches, if count == 0 { 1 } else { 3 });
                assert_decision(
                    &node,
                    &result.decision,
                    result.keys_destroyed,
                    result.removed_derivatives,
                )
                .await;
                assert_eq!(
                    common::count(
                        &node,
                        "SELECT COUNT(*) AS count FROM decision_key WHERE scope_id = $1",
                        vec![Value::from(&ScopeId::of(&bob))]
                    )
                    .await,
                    1
                );
                node = node.recover_app_snapshot().await;
                let repeated = Eraser::new()
                    .erase_scope(&node.handle(), &node.ledger, &scope, &who, 2, now)
                    .await
                    .unwrap();
                assert_eq!(repeated, result);
                assert_decision(
                    &node,
                    &result.decision,
                    result.keys_destroyed,
                    result.removed_derivatives,
                )
                .await;
                node.shutdown().await;
            }
        }
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn completed_scope_batches_are_fenced_and_new_operations_have_their_own_totals() {
        let mut node = common::node().await;
        let scope = common::scope("alice");
        let who = Authority::of(scope.owner.clone());
        let now = UnixSeconds::new(1_700_100_000);
        seed(&node, &scope, 0, true).await;
        let first = Eraser::new()
            .erase_scope(&node.handle(), &node.ledger, &scope, &who, 2, now)
            .await
            .unwrap();
        node = node.recover_app_snapshot().await;
        let new = seed(&node, &scope, 1, true).await;
        assert!(
            Eraser::new()
                .drain_one_batch(&node.handle(), &scope, first.decision.as_str(), 2, now)
                .await
                .is_err(),
            "a completed operation cannot consume new content"
        );
        assert_eq!(
            MemoryRepo::new()
                .get(&node.handle(), &scope, new.id)
                .await
                .unwrap(),
            Some(new)
        );
        let second = Eraser::new()
            .erase_scope(&node.handle(), &node.ledger, &scope, &who, 2, now)
            .await
            .unwrap();
        assert_ne!(first.decision, second.decision);
        for result in [first, second] {
            assert_eq!(
                (
                    result.batches,
                    result.memories,
                    result.keys_destroyed,
                    result.removed_derivatives
                ),
                (1, 1, 1, 4)
            );
            assert_decision(&node, &result.decision, 1, 4).await;
        }
        node.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_progress_is_not_reported_as_known_zero_key_destruction() {
        let node = common::node().await;
        let scope = common::scope("alice");
        let memory = seed(&node, &scope, 0, true).await;
        node.handle()
            .txn(vec![Statement::with_params(
                "INSERT INTO erasure_journal (scope_id, batch, memories, derivatives, at)
             VALUES ($1, 0, 1, 2, 1)",
                vec![Value::from(&ScopeId::of(&scope))],
            )])
            .await
            .unwrap();
        let error = Eraser::new()
            .erase_scope(
                &node.handle(),
                &node.ledger,
                &scope,
                &Authority::of(scope.owner.clone()),
                2,
                UnixSeconds::new(2),
            )
            .await
            .unwrap_err();
        assert!(error.message().contains("no durable key totals"));
        assert_eq!(
            MemoryRepo::new()
                .get(&node.handle(), &scope, memory.id)
                .await
                .unwrap(),
            Some(memory)
        );
        assert_eq!(node.ledger.count().await.unwrap(), 1);
        node.shutdown().await;
    }

    /// D-20: the retry of a standalone cascade reaches the memory that made
    /// its first list stale, and reports one erasure.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stale_cascade_is_prepared_again_and_reaches_the_late_memory() {
        let node = common::node().await;
        let scope = common::scope("alice");
        let origin = seed(&node, &scope, 0, false).await;
        let late = seed(&node, &scope, 1, false).await;
        let who = Authority::of(scope.owner.clone());
        let request = Erasure::new(&scope, origin.id, &who, UnixSeconds::new(2)).cascading();
        let eraser = Eraser::new();
        let stale = eraser
            .prepare_erase(&node.handle(), &scope, origin.id, true, &who, request.at)
            .await
            .unwrap();
        node.handle()
            .txn(vec![Statement::with_params(
                "INSERT INTO memory_derivation (memory_id, parent_id, position, scope_id)
                 VALUES (?1, ?2, 0, ?3)",
                vec![
                    Value::from(late.id.to_string()),
                    Value::from(origin.id.to_string()),
                    Value::from(&ScopeId::of(&scope)),
                ],
            )])
            .await
            .unwrap();
        let erased = eraser
            .erase_prepared(&node.handle(), &node.ledger, &request, stale)
            .await
            .unwrap();
        assert_eq!(erased.cascaded, vec![late.id]);
        for id in [origin.id, late.id] {
            let stored = MemoryRepo::new()
                .get(&node.handle(), &scope, id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.status, Status::Erased);
        }
        node.shutdown().await;
    }
}

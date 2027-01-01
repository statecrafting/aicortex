//! The tables, and the only code allowed to touch them (spec 012).
//!
//! Three of the predecessor's defects were properties of its persistence
//! layer rather than of its ideas, and each is answered here by a mechanism
//! rather than by a convention.
//!
//! - It had **no migrations at all**: the schema was SQL pasted from a
//!   document, so every deployment was a different shape
//!   (`openbrain://no-schema-management`). Here the schema is
//!   [`migrations`], an ordered list of versioned values the chassis applies
//!   through its `migrate` verb, and `serve` refuses to start behind it.
//! - Its **statistics endpoint read every row's metadata** to count things
//!   (`openbrain://stats-loads-everything`). Here every aggregate is a
//!   counter maintained in the writing transaction, and
//!   [`Counters::stats`] is one bounded statement.
//! - Its functions **ran as the database service role** and bypassed row
//!   security, so isolation depended on every call site remembering to
//!   filter (`openbrain://service-role-everywhere`). Here the scope is a
//!   parameter of every call and lands in the statement; there is no method
//!   that reads across scopes and none that takes SQL from a caller.
//!
//! What this crate does not do: decide whether a capture is admissible
//! (013), move a memory between states (014), or own any table a later spec
//! introduces. Those specs add their own migrations to [`migrations`] and
//! their own repositories beside these, each with an `extends` edge on the
//! file it appends to.
//!
//! # Writing
//!
//! A capture is one transaction (constitution XI). The repositories stage
//! statements into the caller's [`rahi_store::TxnBuilder`] and execute
//! nothing:
//!
//! ```no_run
//! # use aicortex_store::{EmbeddingTarget, MemoryRepo};
//! # use rahi_store::{Envelope, StoreHandle, TxnBuilder};
//! # async fn capture(
//! #     store: &StoreHandle,
//! #     admitted: &aicortex_gate::Admitted,
//! #     work: &Envelope,
//! # ) -> Result<(), rahi_types::Error> {
//! let mut txn = TxnBuilder::new();
//! let provenance = admitted.memory().provenance.clone();
//! let embedding = EmbeddingTarget::observe(store).await?;
//! MemoryRepo::new().insert(&mut txn, admitted, &provenance, &embedding, work)?;
//! store.txn(txn.into_statements()).await?;
//! # Ok(())
//! # }
//! ```
//!
//! The memory arrives as an `aicortex_gate::Admitted`, which no code outside
//! the write gate can construct (spec 013 B-1). That is why this crate
//! depends on the gate: the admission boundary is a type, and a type has to
//! be nameable at the seam it guards.
//!
//! A library host installs [`migration_set`] together with the Rahi
//! coordination and receipt sets that it requires. Calling [`migrations`]
//! directly is the standalone cell compatibility path; it is not the host
//! composition contract. Before it migrates, a host runs
//! [`host_schema_preflight`], which refuses a store where the host already
//! uses one of the [`reserved_schema_names`]. A host whose source can deliver
//! the same content twice captures through [`Lifecycle::capture`], which
//! stages into the host's builder like every other call here. Erasure and embedding work use the required Rahi
//! receipt tables in the same transaction as Aicortex state.
//!
//! # Reading
//!
//! Every read names its consistency and says why (B-5). Admission and
//! uniqueness go through the leader ([`MemoryRepo::fingerprint_holder`],
//! [`ScopeRepo::get`]); listings, details and counts read the local replica.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
extern crate self as aicortex_store;

pub mod audit;
pub mod claim_admission_repo;
pub mod claim_proposal_repo;
pub mod claim_repo;
pub mod claims_repo;
pub mod coordination_attention;
pub mod coordination_erasure;
pub mod coordination_findings;
pub mod coordination_fold;
pub mod coordination_grants;
pub mod coordination_handback;
pub mod coordination_history;
mod coordination_plans;
pub mod coordination_read;
pub mod coordination_refusal;
pub mod coordination_repo;
pub mod coordination_report;
pub mod coordination_room;
pub mod coordination_settling;
pub mod coordination_tables;
pub mod coordination_wakeups;
pub mod counters;
pub mod curation_runs;
pub mod curation_tables;
pub mod cursor;
pub mod decision_key;
pub mod decision_outbox;
pub mod decision_ref;
pub use decision_outbox::{DecisionOutbox, DrainReport, OutboxStatus};
pub mod embedding_memory;
pub mod embedding_pass_table;
pub mod embedding_spend_table;
pub mod erasure;
pub mod fingerprint;
pub mod graph_tables;
pub mod host;
pub mod host_preflight;
pub mod import_tables;
pub mod ingest_tables;
pub mod lifecycle;
pub mod memory_repo;
pub mod migrations;
pub mod predicate_registry_repo;
pub mod provenance_repo;
pub mod query_capture;
pub mod query_scrub;
pub mod recall_trace_table;
pub mod reconcile;
pub mod review_tables;
pub mod scope_repo;
pub mod text_postings;
pub mod working_repo;

pub use audit::{EventKind, History, HistoryEvent, MAX_HISTORY_EVENTS, history};
pub use claim_admission_repo::{
    AdmissionDecisions, AdmissionRecord, ClaimAdmissionRepo, policy_digest,
};
pub use claim_proposal_repo::ClaimProposalRepo;
pub use claim_repo::{ClaimAppend, ClaimHistoryPage, ClaimRepo, MAX_CLAIM_PAGE_ROWS, StoredClaim};
pub use coordination_attention::{Attention, Changed, MAX_ATTENTION, attention};
pub use coordination_erasure::{CoordinationEraser, RequestErasure};
pub use coordination_findings::{CoordinationFindings, Known, MAX_STANDING, Settled, Standing};
pub use coordination_fold::{
    Action, Assignee, Caller, Disposition, Expected, Presence, Refusal, RequestState, Transition,
    dependencies_without_cycle,
};
pub use coordination_grants::{CoordinationGrants, GrantChange, GrantKey, HeldGrant};
pub use coordination_handback::{
    HandedBack, MAX_HANDBACKS, MAX_VERIFICATIONS, Verified, WorkReport, WorkReports,
};
pub use coordination_history::{Archived, Claim, HistoryBatch, MAX_HISTORY, Placed};
pub use coordination_read::{
    ANSWERS, Change, Changes, CoordinationReader, Delivery, Fetched, Moved, Position, Read,
    RequestView, Snapshot, as_base64, from_base64,
};
pub use coordination_repo::{
    Asked, CoordinationRepo, Decided, Denial, Occurrence, Prepared, Receipt, Sender, Submission,
    Submitted, WAKEUP_KIND,
};
pub use coordination_report::{
    CoordinationReports, MAX_REPORT_LINES, MAX_REPORTS, Relation, ReportCount, Reported,
};
pub use coordination_room::{MAX_REMOVED, Room};
pub use coordination_settling::{MAX_SETTLING_REASON, Settling};
pub use coordination_wakeups::{CoordinationWakeups, MAX_REQUEUED, WakeupPass};
pub use counters::{Counters, ScopeStats};
pub use curation_tables::{
    CURATION_POSITION_VERSION, CURATION_VERSION, CurationRepo, REVIEW_KINDS_VERSION,
    curation_migration, curation_position_migration, review_kinds_migration,
};
pub use cursor::{Cursor, CursorKey};
pub use decision_key::{DIGEST_ALGORITHM, DecisionKey, DecisionKeyId, DecisionKeyRepo};
pub use decision_ref::{
    DECISION_REF_VERSION, DecisionRefRepo, MAX_JUSTIFICATION_BYTES, MAX_REASON_BYTES, ReasonCode,
    RefKind, decision_ref_migration, validate_decision,
};
pub use embedding_memory::{
    ActiveEmbedding, EMBEDDING_NAMESPACE, EMBEDDING_PROCESSOR, EmbeddingMemory,
    EmbeddingQueueCounts, EmbeddingTarget, FirstModel, KIND_FIRST_ACTIVATION, ReadStore,
    ReembeddingCandidate, activate_first_model, active_embedding, embedding_coverage,
    embedding_memory, embedding_processor, embedding_queue_counts, live_memory_total,
    memories_missing_embedding, reembedding_page, scope_keys_after, stage_active_embedding,
    stage_complete_embedding_coverage_guard, stage_live_memory_guard,
    stage_quarantined_memory_guard,
};
pub use embedding_pass_table::{is_pass_work, stage_pass_marker, stage_pass_marker_removal};
pub use embedding_spend_table::{
    Admission, Approval, Authorized, BatchDebit, CAP_REACHED, EmbeddingSpendRepo, MAX_SPEND_MICROS,
    NOT_AUTHORIZED, Overrun, Settlement, SpendGrant, SpendStatus, SpendTotals,
};
pub use erasure::{
    Authority, CASCADE_TOO_LARGE, DERIVATIVES, Derivative, Erased, Eraser, Erasure, KIND_ERASE,
    KIND_ERASE_SCOPE, MAX_ACCOUNTED_ERASURE_BATCH, MAX_CASCADE_MEMORIES, MAX_ERASURE_BATCH,
    PLANNED, PreparedErasure, ScopeErased, erasure_lease_key,
};
pub use graph_tables::{
    EXTRACTION_PROCESSOR, GRAPH_VERSION, ORIGIN_ERASED, extraction_key, extraction_processor,
    graph_migration, stage_extraction,
};
pub use host::{
    AICORTEX_MIGRATION_SET_NAME, AuthorizedPredicateRegistration, OperatorPredicateConfig,
    PredicateRegistrationGrant, PredicateRegistrationIdentity, PredicateRegistrationPlan,
    PredicateRegistrationRefusal, migration_set,
};
pub use host_preflight::{host_schema_preflight, reserved_schema_names};
pub use import_tables::{
    ClaimedCapture, ImportPosition, ImportRepo, ImportTotals, MAX_NOTED_ROWS, Mapped, MappedGraph,
    NotedRecord, Seen, Surface,
};
pub use ingest_tables::{INGEST_VERSION, ingest_migration};
pub use lifecycle::{Captured, Expired, Lifecycle, MAX_EXPIRY_BATCH, lifecycle_lease_key};
pub use memory_repo::{
    DEFAULT_MAX_BODY_BYTES, DEFAULT_PAGE_ROWS, Listing, MAX_PAGE_ROWS, MemoryFilter, MemoryRepo,
    StatusFilter, fingerprint,
};
pub use migrations::{
    EMBEDDING_MIGRATION_VERSION, EXPECTED_SCHEMA_VERSION, embedding_migration, migrations,
};
pub use predicate_registry_repo::{
    KIND_REGISTER, PredicateRegistryRepo, Registration, document_digest,
};
pub use provenance_repo::ProvenanceRepo;
pub use query_capture::QueryCaptureRepo;
pub use query_scrub::ScrubPattern;
pub use recall_trace_table::{RECALL_TRACE_VERSION, recall_trace_migration};
pub use reconcile::{KIND_RECONCILE, RECONCILE_BATCH, Reconciled};
pub use review_tables::{
    REVIEW_SOURCE_VERSION, REVIEW_VERSION, review_migration, stage_review_sources,
};
pub use scope_repo::{ScopeId, ScopeRepo, ScopeRow};
pub use text_postings::{TEXT_INDEX_VERSION, text_index_migration};

/// The lowercase hex SHA-256 of `material`.
///
/// One digest function for the two derived identities this crate mints with
/// SHA-256: the scope id and the filter digest a cursor is signed over. They
/// share a function so they share a hash: a second one added later for
/// convenience is how two parts of a schema end up disagreeing about what a
/// digest of the same bytes is.
///
/// The content fingerprint was a third of these until spec 014 landed, which
/// owns what content is normalized to before it is digested and specifies
/// BLAKE3 over it (014 B-1). It lives in the `fingerprint` module and shares
/// nothing with this function but the column it is written to.
#[must_use]
pub(crate) fn hex_digest(material: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, material);
    let mut hex = String::with_capacity(digest.as_ref().len() * 2);
    for byte in digest.as_ref() {
        use core::fmt::Write as _;
        // Writing to a `String` is infallible; the result is discarded
        // rather than unwrapped, which the crate's lints forbid.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Operator override storage (068 B-4).
pub mod gate_override_table;
pub use gate_override_table::GateOverrideRepo;

/// Scope-owned webhook credentials (032 D-2).
pub mod webhook_tables;
pub use webhook_tables::WebhookRepo;

/// Credentials for outside sources, sealed at rest (spec 065).
pub mod credential_repo;
pub use credential_repo::{
    CredentialAccount, CredentialError, CredentialInfo, CredentialLabel, CredentialRepo, KeyCounts,
    OpenerGrant, Resealed, RunOpener, SealingKey, SourceSecret, WrittenCredential,
};

/// Counts over the whole deployment, for its operator (spec 043 B-5).
pub mod deployment_counts;
pub use deployment_counts::DeploymentCounts;

/// The scopes and the work given up, for the deployment's operator (043 B-3).
pub mod operator_reads;
pub use operator_reads::{
    CurationRunSummary, DeadCounts, DeadLetter, KIND_QUERY_EXPORT, MAX_OPERATOR_PAGE, ScopeRuns,
    ScopeSummary, SourceRunSummary, actionable_dead_letters, attempts_given_up, dead_letters,
    export_queries, requeue_dead_letters, scope_runs, scope_summaries,
};

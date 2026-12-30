//! The portable archive (spec 042): the format, its records, its writer, and
//! its reader.
//!
//! `format.md` beside this file is the specification, and the types here are
//! its Rust spelling. They are the archive's own: none is a store row or a
//! type of `aicortex-types`, so a change to either cannot change the format
//! silently, and a reader built on them ignores fields it does not know (B-2),
//! which the record types of 050 to 052 refuse to do.
//!
//! [`import`](mod@import) reads memories and the graph back. Typed claims and
//! the predecessor's adapter are later parts of the same spec.

mod claims;
mod coordination;
pub mod export;
pub mod import;
pub mod import_coordination;
mod import_graph;
pub mod import_route;
pub mod read;
pub mod route;
mod vectors;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

pub use export::{ArchiveSink, DEFAULT_PART_BYTES, ExportOptions, export};

/// The specification of the format, as shipped.
pub const FORMAT: &str = include_str!("format.md");
/// What `format` says in every manifest.
pub const FORMAT_NAME: &str = "aicortex-archive";
/// The format this build writes, `major.minor` (B-2).
pub const FORMAT_VERSION: &str = "1.1";
/// The version of the coordination section this build writes (spec 045 D-44).
pub const COORDINATION_VERSION: &str = "1.1";
/// The path of the manifest, the archive's last entry.
pub const MANIFEST_PATH: &str = "manifest.json";
/// The schema version of every record this build writes (B-2).
pub const RECORD_VERSION: u16 = 1;

/// Declare the kinds of record, each with the directory its files are in.
macro_rules! kinds {
    ($($(#[$meta:meta])* $name:ident => $label:literal,)*) => {
        /// A kind of record.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Kind { $($(#[$meta])* $name,)* }

        impl Kind {
            /// Every kind.
            pub const ALL: &'static [Self] = &[$(Self::$name,)*];

            /// The directory, and the manifest's name for the kind.
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$name => $label,)* }
            }
        }
    };
}

kinds! {
    /// [`MentionRecord`].
    Mentions => "mentions",
    /// [`EdgeRecord`].
    Edges => "edges",
    /// [`ContradictionRecord`].
    Contradictions => "contradictions",
    /// [`EntityMergeRecord`].
    EntityMerges => "entity_merges",
    /// [`EntityRecord`].
    Entities => "entities",
    /// [`ClaimRelationRecord`].
    ClaimRelations => "claim_relations",
    /// [`ClaimRetractionRecord`].
    ClaimRetractions => "claim_retractions",
    /// [`ClaimRecord`].
    Claims => "claims",
    /// [`EmbeddingRecord`].
    Embeddings => "embeddings",
    /// [`ProvenanceRecord`].
    Provenance => "provenance",
    /// [`LifecycleRecord`].
    Lifecycle => "lifecycle",
    /// [`MemoryRecord`].
    Memories => "memories",
    /// [`CoordinationSettlementRecord`].
    CoordinationSettlements => "coordination_settlements",
    /// [`CoordinationFindingRecord`].
    CoordinationFindings => "coordination_findings",
    /// [`CoordinationEventRecord`].
    CoordinationEvents => "coordination_events",
    /// [`CoordinationRequestRecord`].
    CoordinationRequests => "coordination_requests",
}

/// Declare the archive's objects. A field marked `?` is left out of the JSON
/// when it is `None`, and is `None` when read from JSON that lacks it. The
/// fields are documented once, in `format.md`.
macro_rules! records {
    ($($(#[$meta:meta])* $name:ident { $($body:tt)* })*) => {
        $(records!(@munch [$(#[$meta])*] $name [] $($body)*);)*
    };
    (@munch [$($meta:tt)*] $name:ident [$($done:tt)*]) => {
        $($meta)*
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        #[allow(missing_docs, reason = "format.md documents every field")]
        pub struct $name { $($done)* }
    };
    (@munch $meta:tt $name:ident [$($done:tt)*]
        $(#[$fm:meta])* $field:ident ?: $ty:ty, $($rest:tt)*) => {
        records!(@munch $meta $name [$($done)*
            $(#[$fm])*
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub $field: Option<$ty>,
        ] $($rest)*);
    };
    (@munch $meta:tt $name:ident [$($done:tt)*]
        $(#[$fm:meta])* $field:ident : $ty:ty, $($rest:tt)*) => {
        records!(@munch $meta $name [$($done)* $(#[$fm])* pub $field: $ty,] $($rest)*);
    };
}

records! {
    /// `manifest.json` (B-1).
    Manifest {
        format: String, format_version: String, produced_by: Producer, exported_at: u64,
        scope: ScopeDescriptor, counts: BTreeMap<String, u64>, embeddings?: ModelDescriptor,
        coordination?: SectionRecord,
        files: Vec<FileEntry>, content_digest: String, over_bounds?: Vec<OverBound>,
    }
    /// Something in the archive that is over a bound of the format, so that a
    /// reader refuses the archive: known at export time, not first at import.
    OverBound { path: String, line?: u64, }
    /// The software that wrote an archive.
    Producer { name: String, version: String, }
    /// The scope an archive holds.
    ScopeDescriptor { owner: String, kind: String, key?: String, created?: u64, }
    /// The model every vector in an archive came from.
    ModelDescriptor {
        model_id: String, revision: u32, dims: u32, normalized: bool, encoding: String,
    }
    /// One file of an archive.
    FileEntry { path: String, kind: String, records: u64, bytes: u64, sha256: String, }

    /// One memory. An erased one has none of the optional fields.
    MemoryRecord {
        schema_version: u16, id: String, kind: String, status: String, superseded_by?: String,
        created: u64, updated: u64, valid_until?: u64, origin_erased: bool,
        history_truncated: bool, text?: String, title?: String, media?: Vec<MediaRecord>,
        actor?: ActorRecord, trust?: TrustRecord, importance?: ImportanceRecord,
        record_version?: u16,
    }
    /// A reference to media, which the archive does not carry.
    MediaRecord { digest: String, media_type: String, bytes?: u64, }
    /// Who did something, as the source recorded it: a claim, not a fact (D-2).
    ActorRecord { kind: String, id: String, label?: String, client?: String, model?: String, }
    /// A trust class, as the source recorded it: a claim, not a grant (B-8).
    TrustRecord { class: String, promoted_by?: String, decision?: String, }
    /// How much a memory mattered.
    ImportanceRecord { base: f32, last_used: u64, uses: u32, }

    /// One capture of a memory.
    ProvenanceRecord {
        schema_version: u16, memory_id: String, ordinal: u32, #[serde(flatten)] origin: Origin,
    }
    /// Where something came from.
    Origin {
        source: SourceRecord, captured_at: u64, ingested_at: u64, extractor?: ExtractorRecord,
        derived_from?: Vec<String>, spans?: Vec<Json>, conversation?: ConversationRecord,
        admission?: OverrideRecord, claimed?: Json, actor?: ActorRecord,
    }
    /// A source.
    SourceRecord { system: String, external_id?: String, locator?: String, }
    /// An extractor.
    ExtractorRecord { name: String, version: String, }
    /// A place in a conversation.
    ConversationRecord { id: String, turn: u32, }
    /// A gate override.
    OverrideRecord { reason_code: String, by: String, decision: String, }
    /// One event in a memory's life.
    LifecycleRecord {
        schema_version: u16, memory_id: String, event: String, at: u64, related?: String,
        decision?: String,
    }

    /// One entity.
    EntityRecord {
        schema_version: u16, id: String, kind: String, canonical?: String, aliases: Vec<String>,
        first_seen: u64, last_seen: u64, merged_into?: String, merged_at?: u64,
    }
    /// One merge of two entities.
    EntityMergeRecord {
        schema_version: u16, id: String, survivor: String, absorbed: String, merged_at: u64,
        retain_until: u64, reversed_at?: u64,
    }
    /// One mention of an entity in a memory.
    MentionRecord {
        schema_version: u16, memory_id: String, entity_id: String, start: u64, end: u64,
        confidence: u32, extractor: String, extractor_version: u32,
    }
    /// One edge of the graph.
    EdgeRecord {
        schema_version: u16, id: String, subject: String, predicate: String,
        object_entity?: String, object_literal?: String, sources: Vec<String>, confidence: u32,
        extractor: String, extractor_version: u32, valid_from: u64, valid_until?: u64,
        status: String, created: u64,
    }
    /// Two edges that disagree.
    ContradictionRecord {
        schema_version: u16, id: String, edge_a: String, edge_b: String, subject: String,
        predicate: String, detected: u64, status: String,
    }

    /// One typed claim. An erased one has none of the optional fields.
    ClaimRecord {
        schema_version: u16, id: String, erased: bool, predicate: PredicateRecord, tx_seq: u64,
        recorded_at: u64, authority: String, subject?: SubjectRecord, value?: Json, slot?: String,
        epistemic?: Json, valid?: Json, source_time?: Json, source_seq?: u64, sourcing?: String,
        supersession?: String, admission?: AdmissionRecord, hostile_content?: bool,
        origin_erased?: bool, provenance?: Origin, record_version?: u16,
    }
    /// A predicate at a version.
    PredicateRecord { namespace: String, name: String, version: u32, }
    /// What a claim is about.
    SubjectRecord { namespace: String, kind: String, key: String, }
    /// How a claim was admitted.
    AdmissionRecord { proposal: String, policy_id: String, policy_version: u32, }
    /// A relation from a claim to a claim or a memory.
    ClaimRelationRecord {
        schema_version: u16, from: String, kind: String, to_kind: String, to: String, tx_seq: u64,
        recorded_at: u64, authority: String, provenance?: Origin,
    }
    /// The withdrawal of a claim.
    ClaimRetractionRecord {
        schema_version: u16, claim_id: String, tx_seq: u64, recorded_at: u64, reason?: String,
        by?: ActorRecord, provenance?: Origin,
    }

    /// What the vector at the same position is of.
    EmbeddingRecord {
        schema_version: u16, memory_id: String, chunk: u32, start: u64, end: u64,
        model_id: String, revision: u32, dims: u32, normalized: bool,
    }

    /// That a section is in the archive, and in which version of its own.
    SectionRecord { version: String, }
    /// One revision of a request. An erased one has no text.
    CoordinationRequestRecord {
        schema_version: u16, id: String, revision: u32, version: u64, conversation: String,
        by: String, work: String, assignee?: String, resolved_by?: String, erased: bool,
        created: u64, changed: u64, content?: Json, resolution?: Json,
    }
    /// One event, with the bytes that it arrived in unless they were erased.
    CoordinationEventRecord {
        schema_version: u16, seq: u64, by: String, client?: String, source: String, id: String,
        kind: String, conversation: String, request?: RevisionRecord, version?: u64,
        work?: String, run?: String, recorded: u64, original?: BytesRecord,
        claimed?: ClaimedRecord,
    }
    /// What the archive that an event was imported from said of it.
    ClaimedRecord {
        seq: u64, by: String, client?: String, revision?: u32, version?: u64, work?: String,
        recorded: u64,
    }
    /// One revision of a request, by name.
    RevisionRecord { id: String, revision: u32, }
    /// Bytes as somebody sent them.
    BytesRecord {
        form: String, encoding: String, algorithm: String, digest: String, bytes: u64,
        data: String,
    }
    /// One finding of a report.
    CoordinationFindingRecord {
        schema_version: u16, report: u64, place: u32, request?: String, by: String,
        client?: String, run?: String, observed: u64, admitted: bool, stands: bool,
        corrected_by?: u64, finding: Json,
    }
    /// One finding that a settlement was about.
    CoordinationSettlementRecord {
        schema_version: u16, seq: u64, report: u64, place: u32, kept: bool, reason: String,
    }
}

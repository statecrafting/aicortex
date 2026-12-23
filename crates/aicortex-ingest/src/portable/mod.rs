//! The portable archive (spec 042): the format, its records, and its writer.
//!
//! `format.md` beside this file is the specification, and the types here are
//! its Rust spelling. They are the archive's own: none is a store row or a
//! type of `aicortex-types`, so a change to either cannot change the format
//! silently, and a reader built on them ignores fields it does not know (B-2),
//! which the record types of 050 to 052 refuse to do.
//!
//! The importer is a later part of the same spec.

pub mod export;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

pub use export::{ArchiveSink, DEFAULT_PART_BYTES, ExportOptions, export};

/// The specification of the format, as shipped.
pub const FORMAT: &str = include_str!("format.md");
/// What `format` says in every manifest.
pub const FORMAT_NAME: &str = "aicortex-archive";
/// The format this build writes, `major.minor` (B-2).
pub const FORMAT_VERSION: &str = "1.0";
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
    /// [`ProvenanceRecord`].
    Provenance => "provenance",
    /// [`LifecycleRecord`].
    Lifecycle => "lifecycle",
    /// [`MemoryRecord`].
    Memories => "memories",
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
        scope: ScopeDescriptor, counts: BTreeMap<String, u64>,
        files: Vec<FileEntry>, content_digest: String,
    }
    /// The software that wrote an archive.
    Producer { name: String, version: String, }
    /// The scope an archive holds.
    ScopeDescriptor { owner: String, kind: String, key?: String, created?: u64, }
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
        admission?: OverrideRecord,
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
}

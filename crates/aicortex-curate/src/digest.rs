//! The digest (spec 034 B-6, D-31): what a scope received and changed in a
//! period, as one memory that holds counts and ids and nothing anyone wrote.
//!
//! This is how one is recognised; the worker that writes them comes next.

use aicortex_store::curation_tables::DIGESTER;
use aicortex_types::Memory;

/// Whether `memory` is a digest a curator wrote.
#[must_use]
pub fn is_digest(memory: &Memory) -> bool {
    memory
        .provenance
        .extractor
        .as_ref()
        .is_some_and(|extractor| extractor.name == DIGESTER)
}

//! How often the gate judged what was offered, by verdict and reason (spec 043
//! B-5).
//!
//! Counted for this process since its start, at each place where something from
//! outside is judged: a capture, a correction, an agent's note, an ingest run, an
//! import, a webhook and the decision feed. A dry run is not counted, and neither
//! is what a curator derives from memories that were judged before. The labels
//! are the gate's own closed words, never text of a candidate.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use aicortex_gate::Verdict;

/// The verdicts, as their labels.
pub const VERDICTS: [&str; 3] = ["admit", "quarantine", "refuse"];

/// The reason label of a verdict that has none.
pub const NO_REASON: &str = "none";

static COUNTS: Mutex<BTreeMap<(&str, &str), u64>> = Mutex::new(BTreeMap::new());

/// The label of `verdict`.
#[must_use]
pub const fn label(verdict: &Verdict) -> &'static str {
    match verdict {
        Verdict::Admit(_) => "admit",
        Verdict::Quarantine(..) => "quarantine",
        Verdict::Refuse(_) => "refuse",
    }
}

/// Count one judgement.
pub fn count(verdict: &Verdict) {
    let reason = verdict.reason().map_or(NO_REASON, |reason| reason.code());
    let mut counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    let count = counts.entry((label(verdict), reason)).or_default();
    *count = count.saturating_add(1);
}

/// The judgements since the process started, by verdict and reason code.
#[must_use]
pub fn counts() -> BTreeMap<(&'static str, &'static str), u64> {
    COUNTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

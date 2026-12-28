//! Retrieval evaluation: a judged corpus, and the standard metrics over it
//! (spec 040).
//!
//! [`corpus`] reads and checks the committed files under `eval/golden/`;
//! [`metrics`] scores a result list against their judgments; [`runner`]
//! loads a corpus into a temporary instance and recalls its queries;
//! [`curation`] does so before and after a curation cycle; [`prereg`] allows
//! and judges the one run of a sealed set; [`external`] measures a public
//! benchmark; and
//! [`report`] writes what it measured and holds it against a baseline.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// Spec 010 B-1, as spec 040 D-10 amends it: `float_arithmetic` is denied
// workspace-wide and allowed in this crate through this one documented allow
// at its root. A mean, a discounted gain and a Wilson interval are ratios and
// logarithms, and the published definitions are the float ones.
#![allow(clippy::float_arithmetic)]

pub mod contradictions;
pub mod corpus;
pub mod curation;
pub mod external;
pub mod judge;
pub mod metrics;
pub mod prereg;
pub mod report;
pub mod runner;

pub use corpus::{
    Category, Corpus, CorpusError, CorpusMemory, CorpusQuery, Judge, JudgeKind, Judgment, Origin,
};
pub use metrics::{Grades, Latency, QueryScores, Rate, Summary};
pub use report::{Baseline, Comparison, Delta, Evidence, LatencyReport, Quality, QueryResult};
pub use runner::{Profile, Run, run};

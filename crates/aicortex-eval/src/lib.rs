//! Retrieval evaluation: a judged corpus, and the standard metrics over it
//! (spec 040).
//!
//! [`corpus`] reads and checks the committed files under `eval/golden/`;
//! [`metrics`] scores a result list against their judgments. Neither runs
//! recall: the runner that does is a later part of the spec.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// Spec 010 B-1, as spec 040 D-10 amends it: `float_arithmetic` is denied
// workspace-wide and allowed in this crate through this one documented allow
// at its root. A mean, a discounted gain and a Wilson interval are ratios and
// logarithms, and the published definitions are the float ones.
#![allow(clippy::float_arithmetic)]

pub mod corpus;
pub mod metrics;

pub use corpus::{
    Category, Corpus, CorpusError, CorpusMemory, CorpusQuery, Judge, JudgeKind, Judgment, Origin,
};
pub use metrics::{Grades, Latency, QueryScores, Rate, Summary};

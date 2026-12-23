//! The metrics of spec 040 B-3 and B-12, with their formulas.
//!
//! Every function here is pure. A result list is taken in the order recall
//! returned it: recall has already broken its own ties (018 B-8), so no
//! metric sees a score or a tie. Two queries' values are always combined in
//! query id order, because float addition depends on the order.
//!
//! In the formulas, `r_1, r_2, ...` is the result list, `g(m)` is the grade
//! the corpus gives memory `m` (0 when it was not judged), and `R` is the
//! number of memories with `g(m) >= 1`, called relevant.
//!
//! Rules that hold for every metric over a result list:
//!
//! - **An undefined value is `None`, never `NaN` and never zero.** With
//!   `R = 0` recall, reciprocal rank and nDCG divide by zero or have nothing
//!   to find. Such a query is a no-answer query, scored by [`no_answer`]
//!   alone, and it leaves the other means instead of pulling them down.
//!   `k = 0` is undefined for the same reason.
//! - **A short list is not padded and not forgiven.** Positions past its end
//!   hold nothing relevant, and precision still divides by `k`.
//! - **An id counts once, at its first position.** Recall never repeats an
//!   id; if a list did, the repeat keeps its position and gains nothing, so
//!   no metric can exceed 1.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use aicortex_types::MemoryId;

/// The grade of every judged memory of one query. An absent id is grade 0.
pub type Grades = BTreeMap<MemoryId, u8>;

/// The 0.975 quantile of the standard normal distribution: 95 percent
/// two-sided.
const Z_95: f64 = 1.959_963_984_540_054;

/// Below this many samples a rate carries a small-sample note (B-12).
pub const SMALL_SAMPLE: u64 = 30;

/// How many memories are relevant: `R`.
fn relevant(grades: &Grades) -> usize {
    grades.values().filter(|grade| **grade >= 1).count()
}

/// The grades at positions 1 to `k`, a repeated id as 0.
fn gained(ranked: &[MemoryId], grades: &Grades, k: usize) -> Vec<u8> {
    let mut seen = BTreeSet::new();
    ranked
        .iter()
        .take(k)
        .map(|id| {
            if seen.insert(*id) {
                grades.get(id).copied().unwrap_or(0)
            } else {
                0
            }
        })
        .collect()
}

/// How many of the first `k` results are relevant.
fn hits(ranked: &[MemoryId], grades: &Grades, k: usize) -> usize {
    gained(ranked, grades, k)
        .iter()
        .filter(|grade| **grade >= 1)
        .count()
}

/// `part / whole`, or `None` when `whole` is 0.
fn ratio(part: usize, whole: usize) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

/// Recall at `k`: `|{relevant in r_1..r_k}| / R`.
///
/// The denominator is `R` even when `R > k`, which is the standard
/// definition: a query with more relevant memories than `k` cannot reach 1.
#[must_use]
pub fn recall_at(ranked: &[MemoryId], grades: &Grades, k: usize) -> Option<f64> {
    if k == 0 {
        return None;
    }
    ratio(hits(ranked, grades, k), relevant(grades))
}

/// Precision at `k`: `|{relevant in r_1..r_k}| / k`.
///
/// `None` when nothing is relevant, so that a no-answer query is scored by
/// [`no_answer`] and not a second time here.
#[must_use]
pub fn precision_at(ranked: &[MemoryId], grades: &Grades, k: usize) -> Option<f64> {
    if relevant(grades) == 0 {
        return None;
    }
    ratio(hits(ranked, grades, k), k)
}

/// Reciprocal rank: `1 / i` for the first position `i` that holds a relevant
/// memory, and 0 when the list holds none. Its mean over queries is the MRR.
///
/// It has no cutoff of its own, so it depends on how many results were asked
/// for; a report states that number.
#[must_use]
pub fn reciprocal_rank(ranked: &[MemoryId], grades: &Grades) -> Option<f64> {
    if relevant(grades) == 0 {
        return None;
    }
    let first = ranked
        .iter()
        .position(|id| grades.get(id).is_some_and(|grade| *grade >= 1));
    first.map_or(Some(0.0), |index| ratio(1, index + 1))
}

/// `sum over i of (2^grade_i - 1) / log2(i + 1)`, positions counted from 1.
fn discounted(grades: &[u8]) -> f64 {
    grades
        .iter()
        .enumerate()
        .map(|(index, grade)| {
            let gain = f64::from(*grade).exp2() - 1.0;
            gain / ((index + 2) as f64).log2()
        })
        .sum()
}

/// Normalized discounted cumulative gain at `k`: `DCG / IDCG`.
///
/// `DCG = sum for i in 1..=k of (2^g(r_i) - 1) / log2(i + 1)`, and `IDCG` is
/// the same sum over the judged grades in descending order. Equal grades have
/// equal gain, so their order in the ideal list cannot change it.
#[must_use]
pub fn ndcg_at(ranked: &[MemoryId], grades: &Grades, k: usize) -> Option<f64> {
    if k == 0 || relevant(grades) == 0 {
        return None;
    }
    let mut ideal: Vec<u8> = grades.values().copied().collect();
    ideal.sort_unstable_by(|left, right| right.cmp(left));
    ideal.truncate(k);
    Some(discounted(&gained(ranked, grades, k)) / discounted(&ideal))
}

/// The no-answer score (FR-005, D-7): 1 when nothing was returned, 0 when
/// anything was. `None` for a query that has a relevant memory.
///
/// This is a scoring rule only. Recall has no relevance floor, so an
/// unrelated query over a scope that holds anything scores 0.
#[must_use]
pub fn no_answer(ranked: &[MemoryId], grades: &Grades) -> Option<f64> {
    (relevant(grades) == 0).then_some(if ranked.is_empty() { 1.0 } else { 0.0 })
}

/// Every B-3 quality metric of one query.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QueryScores {
    /// [`recall_at`] 5.
    pub recall_at_5: Option<f64>,
    /// [`recall_at`] 10.
    pub recall_at_10: Option<f64>,
    /// [`recall_at`] 20.
    pub recall_at_20: Option<f64>,
    /// [`precision_at`] 5.
    pub precision_at_5: Option<f64>,
    /// [`reciprocal_rank`].
    pub reciprocal_rank: Option<f64>,
    /// [`ndcg_at`] 10.
    pub ndcg_at_10: Option<f64>,
    /// [`no_answer`].
    pub no_answer: Option<f64>,
    /// Whether recall marked the result set truncated (018 B-9).
    pub truncated: bool,
}

impl QueryScores {
    /// Score one query's result list.
    #[must_use]
    pub fn of(ranked: &[MemoryId], grades: &Grades, truncated: bool) -> Self {
        Self {
            recall_at_5: recall_at(ranked, grades, 5),
            recall_at_10: recall_at(ranked, grades, 10),
            recall_at_20: recall_at(ranked, grades, 20),
            precision_at_5: precision_at(ranked, grades, 5),
            reciprocal_rank: reciprocal_rank(ranked, grades),
            ndcg_at_10: ndcg_at(ranked, grades, 10),
            no_answer: no_answer(ranked, grades),
            truncated,
        }
    }
}

/// The means over a query set. Each is the arithmetic mean over the queries
/// the metric is defined for, and `None` when there are none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    /// How many queries were scored.
    pub queries: usize,
    /// How many of them have no relevant memory.
    pub no_answer_queries: usize,
    /// Mean recall at 5.
    pub recall_at_5: Option<f64>,
    /// Mean recall at 10.
    pub recall_at_10: Option<f64>,
    /// Mean recall at 20.
    pub recall_at_20: Option<f64>,
    /// Mean precision at 5.
    pub precision_at_5: Option<f64>,
    /// Mean reciprocal rank.
    pub mrr: Option<f64>,
    /// Mean nDCG at 10.
    pub ndcg_at_10: Option<f64>,
    /// The share of no-answer queries that returned nothing.
    pub no_answer_rate: Option<f64>,
    /// The share of all queries whose result set was truncated.
    pub truncation_rate: Option<f64>,
}

impl Summary {
    /// Average the scores of a query set, keyed by query id.
    ///
    /// The map fixes the order of addition, so the same scores give the same
    /// bits however they were collected.
    #[must_use]
    pub fn of(scores: &BTreeMap<String, QueryScores>) -> Self {
        let mean = |metric: fn(&QueryScores) -> Option<f64>| {
            let values: Vec<f64> = scores.values().filter_map(metric).collect();
            (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
        };
        let truncated = scores.values().filter(|score| score.truncated).count();
        Self {
            queries: scores.len(),
            no_answer_queries: scores
                .values()
                .filter(|score| score.no_answer.is_some())
                .count(),
            recall_at_5: mean(|score| score.recall_at_5),
            recall_at_10: mean(|score| score.recall_at_10),
            recall_at_20: mean(|score| score.recall_at_20),
            precision_at_5: mean(|score| score.precision_at_5),
            mrr: mean(|score| score.reciprocal_rank),
            ndcg_at_10: mean(|score| score.ndcg_at_10),
            no_answer_rate: mean(|score| score.no_answer),
            truncation_rate: ratio(truncated, scores.len()),
        }
    }
}

/// The latency percentiles of B-3, for one channel or for the fused recall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Latency {
    /// The median.
    pub p50: Duration,
    /// The 95th percentile.
    pub p95: Duration,
    /// The 99th percentile.
    pub p99: Duration,
}

impl Latency {
    /// Nearest-rank percentiles: with `n` samples in ascending order, `p` is
    /// the sample at position `ceil(p / 100 * n)`, so every value reported is
    /// one that was measured. `None` without samples.
    #[must_use]
    pub fn of(samples: &[Duration]) -> Option<Self> {
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let at = |percent: usize| {
            let position = (percent * sorted.len()).div_ceil(100);
            sorted.get(position.checked_sub(1)?).copied()
        };
        Some(Self {
            p50: at(50)?,
            p95: at(95)?,
            p99: at(99)?,
        })
    }
}

/// A share of a sample with its Wilson 95 percent interval (B-12).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    /// `x / n`.
    pub rate: f64,
    /// The interval's lower bound, never below 0.
    pub low: f64,
    /// The interval's upper bound, never above 1.
    pub high: f64,
    /// Whether `n` is below [`SMALL_SAMPLE`].
    pub small_sample: bool,
}

impl Rate {
    /// The Wilson score interval for `x` positives among `n`. With `p = x / n`
    /// and `z` = 1.959964:
    ///
    /// ```text
    /// (p + z^2 / 2n  -/+  z * sqrt(p (1 - p) / n + z^2 / 4n^2)) / (1 + z^2 / n)
    /// ```
    ///
    /// `None` when `n` is 0 or `x > n`, neither of which is a sample.
    #[must_use]
    pub fn wilson_95(x: u64, n: u64) -> Option<Self> {
        if n == 0 || x > n {
            return None;
        }
        let count = n as f64;
        let rate = x as f64 / count;
        let z2 = Z_95 * Z_95;
        let scale = 1.0 + z2 / count;
        let center = (rate + z2 / (2.0 * count)) / scale;
        let spread =
            Z_95 * (rate * (1.0 - rate) / count + z2 / (4.0 * count * count)).sqrt() / scale;
        // At the ends the bound is exactly 0 or 1 and only rounding moves it.
        Some(Self {
            rate,
            low: if x == 0 {
                0.0
            } else {
                (center - spread).max(0.0)
            },
            high: if x == n {
                1.0
            } else {
                (center + spread).min(1.0)
            },
            small_sample: n < SMALL_SAMPLE,
        })
    }
}

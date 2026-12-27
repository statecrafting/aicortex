//! The reports of a run, the baseline, and the comparison between them (spec
//! 040 B-5, B-7, D-9).
//!
//! All four are TOML. The quality report holds nothing that changes between
//! two runs of the same inputs: no time, no path, no duration. A float is
//! written in its shortest form that reads back to the same bits, so a
//! baseline written from a report compares equal to it. No memory body and no
//! query text appears in any of them, only ids.
//!
//! A baseline:
//!
//! ```toml
//! format = 1
//! commit = "0123abc"     # the commit that was measured
//! date = "2026-12-22"
//! corpus = "golden"
//! profile = "default"
//! k = 20
//! model = "a-model"
//!
//! [tolerance]            # how far each metric may move the wrong way
//! recall_at_10 = 0.01
//!
//! [metrics]
//! recall_at_10 = 0.9
//!
//! [queries.office-city]  # the values the per-query deltas are against
//! recall_at_10 = 1.0
//! ```
//!
//! Every metric a run defines is in `metrics` with a tolerance. Lower is
//! better for `truncation_rate` alone.
//!
//! The quality report also says what each evidence unit of 025 costs and holds
//! (AC-4): the means in `[evidence]`, each query in `[queries.<id>.evidence]`,
//! one line per unit. A baseline does not record them and `check` does not
//! judge them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Duration;

use aicortex_recall::Weights;
use aicortex_recall::delivery::{DeliveryReport, Reason};
use aicortex_types::MemoryId;
use rahi_types::Error;
use serde::Deserialize;

use crate::corpus::{Category, FORMAT};
use crate::metrics::{Grades, Latency, QueryScores, Summary, recall_at};

/// The one metric that is worse when it rises.
const TRUNCATION: &str = "truncation_rate";

/// Rounding room, so that a fall of exactly the tolerance passes.
const EPSILON: f64 = 1e-9;

/// The tolerances a new baseline starts with. They are guesses, to be changed
/// in the baseline file once runs show how much the metrics move: a small one
/// for the graded means, none for the two rates, which count whole queries.
const DEFAULT_TOLERANCES: [(&str, f64); 8] = [
    ("recall_at_5", 0.01),
    ("recall_at_10", 0.01),
    ("recall_at_20", 0.01),
    ("precision_at_5", 0.01),
    ("mrr", 0.01),
    ("ndcg_at_10", 0.01),
    ("no_answer_rate", 0.0),
    (TRUNCATION, 0.0),
];

/// Metric values by name. A metric that is undefined is absent.
pub type Metrics = BTreeMap<String, f64>;

fn metrics_of<const N: usize>(values: [(&str, Option<f64>); N]) -> Metrics {
    values
        .into_iter()
        .filter_map(|(name, value)| Some((name.to_owned(), value?)))
        .collect()
}

pub(crate) fn summary_metrics(summary: &Summary) -> Metrics {
    metrics_of([
        ("recall_at_5", summary.recall_at_5),
        ("recall_at_10", summary.recall_at_10),
        ("recall_at_20", summary.recall_at_20),
        ("precision_at_5", summary.precision_at_5),
        ("mrr", summary.mrr),
        ("ndcg_at_10", summary.ndcg_at_10),
        ("no_answer_rate", summary.no_answer_rate),
        (TRUNCATION, summary.truncation_rate),
    ])
}

fn query_metrics(scores: &QueryScores) -> Metrics {
    metrics_of([
        ("recall_at_5", scores.recall_at_5),
        ("recall_at_10", scores.recall_at_10),
        ("recall_at_20", scores.recall_at_20),
        ("precision_at_5", scores.precision_at_5),
        ("reciprocal_rank", scores.reciprocal_rank),
        ("ndcg_at_10", scores.ndcg_at_10),
        ("no_answer", scores.no_answer),
        ("truncated", Some(f64::from(u8::from(scores.truncated)))),
    ])
}

/// A category as `queries.toml` spells it.
const fn category_name(category: Category) -> &'static str {
    match category {
        Category::ExactLookup => "exact_lookup",
        Category::Paraphrase => "paraphrase",
        Category::MultiHop => "multi_hop",
        Category::TemporalPreference => "temporal_preference",
        Category::Negation => "negation",
        Category::Superseded => "superseded",
        Category::NoAnswer => "no_answer",
    }
}

/// A TOML basic string.
pub(crate) fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn table(out: &mut String, header: &str, metrics: &Metrics) {
    let _ = writeln!(out, "\n[{header}]");
    for (name, value) in metrics {
        let _ = writeln!(out, "{name} = {value:?}");
    }
}

/// The evidence units a request can name (025 B-1), in that order. `window` has
/// the radius a request gets when it names none.
pub const UNITS: [&str; 4] = ["chunk", "window", "record", "auto"];

/// What delivering one query's results in one unit cost and held (025 B-11).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Evidence {
    /// The whole payload, in the units of the counter that ships.
    pub tokens: u64,
    /// The results that are in the payload.
    pub delivered: usize,
    /// Of those, the ones the budget made smaller than the unit asked for.
    pub reduced: usize,
    /// The results that are not in the payload.
    pub dropped: usize,
    /// How many of the relevant memories are in the payload, as a share.
    pub recall: Option<f64>,
}

impl Evidence {
    /// Read it off a delivery's report.
    #[must_use]
    pub fn of(report: &DeliveryReport, grades: &Grades) -> Self {
        let delivered: Vec<MemoryId> = report.results.iter().map(|r| r.memory_id).collect();
        Self {
            tokens: report.used,
            delivered: delivered.len(),
            reduced: report
                .results
                .iter()
                .filter(|result| {
                    result.reason == Reason::Cut
                        || result
                            .delivered
                            .is_some_and(|unit| unit != result.requested)
                })
                .count(),
            dropped: report.dropped.len(),
            // At least 1, because recall at 0 is undefined and an empty
            // payload has found nothing.
            recall: recall_at(&delivered, grades, delivered.len().max(1)),
        }
    }
}

/// One line of an evidence table.
fn evidence_line(out: &mut String, unit: &str, cells: [(&str, Option<f64>); 5]) {
    let cells: Vec<String> = cells
        .into_iter()
        .filter_map(|(name, value)| Some(format!("{name} = {:?}", value?)))
        .collect();
    let _ = writeln!(out, "{unit} = {{ {} }}", cells.join(", "));
}

/// The mean of the values there are.
fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, count) = values.fold((0.0, 0_u32), |(sum, count), value| (sum + value, count + 1));
    (count > 0).then(|| sum / f64::from(count))
}

/// What one query returned and scored.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryResult {
    /// What the query tests.
    pub category: Category,
    /// Its scores.
    pub scores: QueryScores,
    /// The ids returned, best first.
    pub returned: Vec<MemoryId>,
    /// What each evidence unit made of them, by the names in [`UNITS`].
    pub evidence: BTreeMap<&'static str, Evidence>,
}

/// The deterministic report of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct Quality {
    /// The corpus's name.
    pub corpus: String,
    /// The profile's name.
    pub profile: String,
    /// Results asked for per query, which MRR depends on (D-15).
    pub k: usize,
    /// The embedding model.
    pub model: String,
    /// Its dimension.
    pub dims: u16,
    /// What the clock read, in Unix seconds.
    pub clock: u64,
    /// The channel weights.
    pub weights: Weights,
    /// The means.
    pub summary: Summary,
    /// Each query, by id.
    pub queries: BTreeMap<String, QueryResult>,
}

impl Quality {
    /// The report's text.
    #[must_use]
    pub fn to_toml(&self) -> String {
        let Weights {
            vector,
            text,
            recency,
            graph,
        } = self.weights;
        let mut out = format!(
            "format = {FORMAT}\ncorpus = {}\nprofile = {}\nk = {}\nmodel = {}\ndims = {}\n\
             clock = {}\nqueries_scored = {}\nno_answer_queries = {}\n\
             weights = {{ vector = {vector:?}, text = {text:?}, recency = {recency:?}, graph = {graph:?} }}\n",
            quoted(&self.corpus),
            quoted(&self.profile),
            self.k,
            quoted(&self.model),
            self.dims,
            self.clock,
            self.summary.queries,
            self.summary.no_answer_queries,
        );
        table(&mut out, "metrics", &summary_metrics(&self.summary));
        out.push_str("\n[evidence]\n");
        for unit in UNITS {
            let rows = || self.queries.values().filter_map(|q| q.evidence.get(unit));
            evidence_line(
                &mut out,
                unit,
                [
                    ("tokens", mean(rows().map(|e| e.tokens as f64))),
                    ("delivered", mean(rows().map(|e| e.delivered as f64))),
                    ("reduced", mean(rows().map(|e| e.reduced as f64))),
                    ("dropped", mean(rows().map(|e| e.dropped as f64))),
                    ("recall", mean(rows().filter_map(|e| e.recall))),
                ],
            );
        }
        for (id, result) in &self.queries {
            // Query ids are lowercase letters, digits and hyphens, so each is
            // a bare key.
            table(
                &mut out,
                &format!("queries.{id}"),
                &query_metrics(&result.scores),
            );
            let returned: Vec<String> = result
                .returned
                .iter()
                .map(|memory| quoted(&memory.to_string()))
                .collect();
            let category = category_name(result.category);
            let _ = writeln!(out, "category = {}", quoted(category));
            let _ = writeln!(out, "returned = [{}]", returned.join(", "));
            let _ = writeln!(out, "\n[queries.{id}.evidence]");
            for unit in UNITS {
                let Some(e) = result.evidence.get(unit) else {
                    continue;
                };
                evidence_line(
                    &mut out,
                    unit,
                    [
                        ("tokens", Some(e.tokens as f64)),
                        ("delivered", Some(e.delivered as f64)),
                        ("reduced", Some(e.reduced as f64)),
                        ("dropped", Some(e.dropped as f64)),
                        ("recall", e.recall),
                    ],
                );
            }
        }
        out
    }
}

/// The report that is never compared (D-9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatencyReport {
    /// The whole run, from booting the instance to its shutdown.
    pub elapsed: Duration,
    /// What the profile allows for it.
    pub budget: Duration,
    /// Recall over all channels.
    pub fused: Latency,
    /// Recall restricted to one channel, by channel name.
    pub channels: BTreeMap<&'static str, Latency>,
}

impl LatencyReport {
    /// Whether the run stayed inside its time budget (FR-004).
    #[must_use]
    pub fn within_budget(&self) -> bool {
        self.elapsed <= self.budget
    }

    /// The report's text, in microseconds.
    #[must_use]
    pub fn to_toml(&self) -> String {
        let mut out = format!(
            "format = {FORMAT}\nelapsed_us = {}\nbudget_us = {}\n",
            self.elapsed.as_micros(),
            self.budget.as_micros()
        );
        let rows = core::iter::once(("fused", &self.fused)).chain(
            self.channels
                .iter()
                .map(|(channel, latency)| (*channel, latency)),
        );
        for (name, latency) in rows {
            let _ = writeln!(
                out,
                "\n[{name}]\np50_us = {}\np95_us = {}\np99_us = {}",
                latency.p50.as_micros(),
                latency.p95.as_micros(),
                latency.p99.as_micros()
            );
        }
        out
    }
}

/// The last accepted metrics of one profile (B-5).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    format: u32,
    /// The commit that was measured.
    pub commit: String,
    /// The day it was accepted.
    pub date: String,
    /// The corpus it was measured on.
    pub corpus: String,
    /// The profile it was measured under.
    pub profile: String,
    /// Results asked for per query.
    pub k: usize,
    /// The embedding model.
    pub model: String,
    /// How far each metric may move the wrong way.
    pub tolerance: Metrics,
    /// The means.
    pub metrics: Metrics,
    /// Each query's values.
    pub queries: BTreeMap<String, Metrics>,
}

impl Baseline {
    /// The baseline that records `quality`, with the starting tolerances.
    #[must_use]
    pub fn of(quality: &Quality, commit: &str, date: &str) -> Self {
        let metrics = summary_metrics(&quality.summary);
        let tolerance = DEFAULT_TOLERANCES
            .iter()
            .filter(|(name, _)| metrics.contains_key(*name))
            .map(|(name, value)| ((*name).to_owned(), *value))
            .collect();
        Self {
            format: FORMAT,
            commit: commit.to_owned(),
            date: date.to_owned(),
            corpus: quality.corpus.clone(),
            profile: quality.profile.clone(),
            k: quality.k,
            model: quality.model.clone(),
            tolerance,
            metrics,
            queries: quality
                .queries
                .iter()
                .map(|(id, result)| (id.clone(), query_metrics(&result.scores)))
                .collect(),
        }
    }

    /// Read a baseline file's text.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a file that is not the documented shape,
    /// records nothing, holds a value that is not a finite number of 0 or
    /// more, or does not give each metric exactly one tolerance.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let refuse = |reason: String| Error::Validation(format!("baseline: {reason}"));
        let baseline: Self = toml::from_str(text).map_err(|error| refuse(error.to_string()))?;
        if baseline.format != FORMAT {
            return Err(refuse(format!(
                "format {} is not supported",
                baseline.format
            )));
        }
        if baseline.metrics.is_empty() {
            return Err(refuse("it records no metric".to_owned()));
        }
        if !baseline.metrics.keys().eq(baseline.tolerance.keys()) {
            return Err(refuse(
                "[tolerance] and [metrics] do not name the same metrics".to_owned(),
            ));
        }
        let mut values = baseline
            .metrics
            .iter()
            .chain(&baseline.tolerance)
            .chain(baseline.queries.values().flatten());
        if let Some((name, value)) = values.find(|(_, v)| !(v.is_finite() && **v >= 0.0)) {
            return Err(refuse(format!("{name} is {value}")));
        }
        Ok(baseline)
    }

    /// The baseline file's text.
    #[must_use]
    pub fn to_toml(&self) -> String {
        let mut out = format!(
            "format = {}\ncommit = {}\ndate = {}\ncorpus = {}\nprofile = {}\nk = {}\nmodel = {}\n",
            self.format,
            quoted(&self.commit),
            quoted(&self.date),
            quoted(&self.corpus),
            quoted(&self.profile),
            self.k,
            quoted(&self.model),
        );
        table(&mut out, "tolerance", &self.tolerance);
        table(&mut out, "metrics", &self.metrics);
        for (id, metrics) in &self.queries {
            table(&mut out, &format!("queries.{id}"), metrics);
        }
        out
    }
}

/// A value before and after. `None` is undefined.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Delta {
    /// In the baseline.
    pub was: Option<f64>,
    /// In this run.
    pub now: Option<f64>,
}

impl Delta {
    fn text(self) -> String {
        let show =
            |value: Option<f64>| value.map_or_else(|| "none".to_owned(), |v| format!("{v:?}"));
        quoted(&format!("{} -> {}", show(self.was), show(self.now)))
    }
}

/// The metrics that differ between two sets of values.
fn deltas(was: &Metrics, now: &Metrics) -> BTreeMap<String, Delta> {
    let names: BTreeSet<&String> = was.keys().chain(now.keys()).collect();
    names
        .into_iter()
        .filter_map(|name| {
            let delta = Delta {
                was: was.get(name).copied(),
                now: now.get(name).copied(),
            };
            (delta.was.map(f64::to_bits) != delta.now.map(f64::to_bits))
                .then(|| (name.clone(), delta))
        })
        .collect()
}

/// A run held against a baseline.
#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    /// The metrics that moved the wrong way by more than their tolerance.
    pub regressions: BTreeMap<String, Delta>,
    /// Every mean that changed.
    pub metrics: BTreeMap<String, Delta>,
    /// Every query value that changed, by query id (B-7).
    pub queries: BTreeMap<String, BTreeMap<String, Delta>>,
}

impl Comparison {
    /// Compare `quality` with `baseline`.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when the two do not measure the same thing: a
    /// different corpus, profile, `k` or set of queries, or a metric the run
    /// defines and the baseline has never recorded.
    pub fn of(baseline: &Baseline, quality: &Quality) -> Result<Self, Error> {
        let refuse = |reason: String| {
            Error::Validation(format!(
                "the baseline does not measure this run: {reason}; record a new one"
            ))
        };
        if baseline.corpus != quality.corpus
            || baseline.profile != quality.profile
            || baseline.k != quality.k
        {
            return Err(refuse(format!(
                "it is of corpus {}, profile {}, k {}",
                baseline.corpus, baseline.profile, baseline.k
            )));
        }
        if !baseline.queries.keys().eq(quality.queries.keys()) {
            return Err(refuse("the queries differ".to_owned()));
        }
        let now = summary_metrics(&quality.summary);
        if let Some(name) = now
            .keys()
            .find(|name| !baseline.metrics.contains_key(*name))
        {
            return Err(refuse(format!("it has no {name}")));
        }
        let metrics = deltas(&baseline.metrics, &now);
        let regressions = metrics
            .iter()
            .filter(|(name, delta)| {
                let tolerance = baseline.tolerance.get(*name).copied().unwrap_or(0.0);
                match (delta.was, delta.now) {
                    (Some(was), Some(now)) => {
                        let worse = if *name == TRUNCATION {
                            now - was
                        } else {
                            was - now
                        };
                        worse > tolerance + EPSILON
                    }
                    // A metric that stopped being measured has not held.
                    (_, now) => now.is_none(),
                }
            })
            .map(|(name, delta)| (name.clone(), *delta))
            .collect();
        let queries = quality
            .queries
            .iter()
            .filter_map(|(id, result)| {
                let changed = deltas(baseline.queries.get(id)?, &query_metrics(&result.scores));
                (!changed.is_empty()).then(|| (id.clone(), changed))
            })
            .collect();
        Ok(Self {
            regressions,
            metrics,
            queries,
        })
    }

    /// Whether no metric regressed.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.regressions.is_empty()
    }

    /// The comparison's text, appended to the quality report.
    #[must_use]
    pub fn to_toml(&self) -> String {
        let mut out = format!("\n[comparison]\npassed = {}\n", self.passed());
        let mut section = |header: &str, deltas: &BTreeMap<String, Delta>| {
            if !deltas.is_empty() {
                let _ = writeln!(out, "\n[comparison.{header}]");
                for (name, delta) in deltas {
                    let _ = writeln!(out, "{name} = {}", delta.text());
                }
            }
        };
        section("regressions", &self.regressions);
        section("metrics", &self.metrics);
        for (id, deltas) in &self.queries {
            section(&format!("queries.{id}"), deltas);
        }
        out
    }
}

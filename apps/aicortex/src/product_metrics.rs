//! The product's figures on the chassis's `/metrics` (spec 043 B-5).
//!
//! `docs/operations.md` lists every metric of the product; this file holds the
//! ones that no other service of the cell reports. No label names a person, a
//! scope or a memory.
#![forbid(unsafe_code)]

use std::{collections::BTreeMap, future::Future, time::Duration};

use aicortex_api::verdicts;
use aicortex_curate::ReviewKind;
use aicortex_store::DeploymentCounts;
use prometheus::{
    IntCounterVec, IntGauge, IntGaugeVec, Opts, Registry,
    core::{Collector, Desc},
    proto::MetricFamily,
};
use rahi_cli::{ManagedService, ServiceShutdown};
use rahi_edge::AppState;
use rahi_store::StoreHandle;
use rahi_types::{Error, Result};

use crate::egress_status;

/// Managed service name.
pub const COLLECTOR_NAME: &str = "product-metrics";

/// How often the counts are read.
const INTERVAL: Duration = Duration::from_secs(30);
/// How long one read may walk the scopes.
const BUDGET: Duration = Duration::from_secs(10);

/// The values each label starts with, so a count of none is a 0 and not a gap.
const STATUSES: [&str; 5] = ["active", "quarantined", "superseded", "expired", "erased"];
const RUN_STATES: [&str; 5] = ["running", "held", "completed", "exhausted", "failed"];

/// `ReviewKind` is the vocabulary.
fn review_kinds() -> [&'static str; 9] {
    ReviewKind::ALL.map(ReviewKind::label)
}

fn config(error: prometheus::Error) -> Error {
    Error::Config(error.to_string())
}

/// The counts read from the store.
#[derive(Clone, Debug)]
pub struct Gauges {
    memories: IntGaugeVec,
    reviews: IntGaugeVec,
    runs: IntGaugeVec,
    partial: IntGauge,
}

impl Gauges {
    /// Gauges on `registry`.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when a name is already registered.
    pub fn new(registry: &Registry) -> Result<Self> {
        let by = |name: &str, help: &str, label: &str, values: &[&str]| -> Result<IntGaugeVec> {
            let gauge = IntGaugeVec::new(Opts::new(name, help), &[label]).map_err(config)?;
            for value in values {
                gauge.with_label_values(&[*value]).set(0);
            }
            registry.register(Box::new(gauge.clone())).map_err(config)?;
            Ok(gauge)
        };
        let memories = by(
            "aicortex_memories",
            "Memories by status, across all scopes",
            "status",
            &STATUSES,
        )?;
        let reviews = by(
            "aicortex_review_items_open",
            "Review items waiting for a person, by kind, across all scopes",
            "kind",
            &review_kinds(),
        )?;
        let runs = by(
            "aicortex_curation_runs_recorded",
            "Curation runs on record by state, across all scopes",
            "state",
            &RUN_STATES,
        )?;
        let partial = IntGauge::new(
            "aicortex_counts_partial",
            "1 when the last read ran out of time, so the counts are a lower bound",
        )
        .map_err(config)?;
        registry
            .register(Box::new(partial.clone()))
            .map_err(config)?;
        Ok(Self {
            memories,
            reviews,
            runs,
            partial,
        })
    }

    /// Show what one read found.
    pub fn record(&self, counts: &DeploymentCounts) {
        let show = |gauge: &IntGaugeVec, known: &[&str], found: &BTreeMap<String, u64>| {
            for label in known {
                if !found.contains_key(*label) {
                    gauge.with_label_values(&[*label]).set(0);
                }
            }
            for (label, count) in found {
                gauge
                    .with_label_values(&[label.as_str()])
                    .set(i64::try_from(*count).unwrap_or(i64::MAX));
            }
        };
        show(&self.memories, &STATUSES, &counts.memories);
        show(&self.reviews, &review_kinds(), &counts.reviews);
        show(&self.runs, &RUN_STATES, &counts.runs);
        self.partial.set(i64::from(!counts.complete));
    }
}

/// One figure of a counter: its label values, and the count.
type Figures = Vec<(Vec<String>, u64)>;

/// A counter that another part of the process keeps, read whenever `/metrics`
/// is asked for.
struct Kept {
    described: IntCounterVec,
    family: fn() -> Result<IntCounterVec>,
    read: fn() -> Figures,
}

impl Kept {
    fn new(family: fn() -> Result<IntCounterVec>, read: fn() -> Figures) -> Result<Self> {
        Ok(Self {
            described: family()?,
            family,
            read,
        })
    }
}

impl Collector for Kept {
    fn desc(&self) -> Vec<&Desc> {
        self.described.desc()
    }

    fn collect(&self) -> Vec<MetricFamily> {
        let Ok(family) = (self.family)() else {
            return Vec::new();
        };
        for (labels, count) in (self.read)() {
            family.with_label_values(&labels).inc_by(count);
        }
        family.collect()
    }
}

/// The calls that `GET /api/v1/status` shows (041 B-7).
fn outbound_calls() -> Result<IntCounterVec> {
    let opts = Opts::new(
        "aicortex_outbound_calls_total",
        "Calls made to each outside host since the start",
    );
    IntCounterVec::new(opts, &["host"]).map_err(config)
}

fn calls() -> Figures {
    let calls = egress_status::calls().into_iter();
    calls.map(|(host, count)| (vec![host], count)).collect()
}

/// The gate's judgements of what was offered.
fn gate_verdicts() -> Result<IntCounterVec> {
    let opts = Opts::new(
        "aicortex_gate_verdicts_total",
        "What the write gate decided about offered memories since the start",
    );
    IntCounterVec::new(opts, &["verdict", "reason"]).map_err(config)
}

fn judged() -> Figures {
    let mut counts = verdicts::counts();
    // Captures have a rate from the start, also while there are none.
    counts.entry(("admit", verdicts::NO_REASON)).or_default();
    let counts = counts.into_iter();
    counts
        .map(|((verdict, reason), count)| (vec![verdict.to_owned(), reason.to_owned()], count))
        .collect()
}

/// Register the metrics and compose the service that keeps them current.
///
/// # Errors
///
/// [`Error::Config`] when a metric's name is taken.
pub fn compose(state: &AppState, shutdown: &ServiceShutdown) -> Result<Vec<ManagedService>> {
    let Some(obs) = rahi_edge::obs::current() else {
        return Ok(Vec::new());
    };
    let registry = obs.metrics().registry();
    for kept in [
        Kept::new(outbound_calls, calls)?,
        Kept::new(gate_verdicts, judged)?,
    ] {
        registry.register(Box::new(kept)).map_err(config)?;
    }
    let gauges = Gauges::new(registry)?;
    let signal = shutdown.clone();
    let stop = move || {
        let signal = signal.clone();
        async move { signal.cancelled().await }
    };
    Ok(vec![ManagedService::new(
        COLLECTOR_NAME,
        collect(state.store().clone(), gauges, stop),
    )])
}

/// Read the counts until `stop` resolves. A failed read leaves the last values.
///
/// # Errors
///
/// Never.
pub async fn collect<S, Fut>(store: StoreHandle, gauges: Gauges, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let read = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            read = DeploymentCounts::read(&store, BUDGET) => read,
        };
        if let Ok(counts) = read {
            gauges.record(&counts);
        }
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(INTERVAL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn text(registry: &Registry) -> String {
        prometheus::TextEncoder::new()
            .encode_to_string(&registry.gather())
            .unwrap()
    }

    #[test]
    fn a_count_that_is_gone_returns_to_zero() {
        let registry = Registry::new();
        let gauges = Gauges::new(&registry).unwrap();
        assert!(text(&registry).contains("aicortex_memories{status=\"erased\"} 0"));

        let mut counts = DeploymentCounts::default();
        counts.memories.insert("active".to_owned(), 7);
        counts.reviews.insert("quarantine".to_owned(), 2);
        counts.runs.insert("held".to_owned(), 1);
        gauges.record(&counts);
        let shown = text(&registry);
        for line in [
            "aicortex_memories{status=\"active\"} 7",
            "aicortex_review_items_open{kind=\"quarantine\"} 2",
            "aicortex_curation_runs_recorded{state=\"held\"} 1",
            "aicortex_counts_partial 1",
        ] {
            assert!(shown.contains(line), "{line} in {shown}");
        }

        gauges.record(&DeploymentCounts {
            complete: true,
            ..DeploymentCounts::default()
        });
        let shown = text(&registry);
        for line in [
            "aicortex_memories{status=\"active\"} 0",
            "aicortex_review_items_open{kind=\"quarantine\"} 0",
            "aicortex_curation_runs_recorded{state=\"held\"} 0",
            "aicortex_counts_partial 0",
        ] {
            assert!(shown.contains(line), "{line} in {shown}");
        }
    }

    #[test]
    fn a_kept_counter_is_read_when_the_page_is() {
        let registry = Registry::new();
        let calls = || vec![(vec!["models.example".to_owned()], 3)];
        registry
            .register(Box::new(Kept::new(outbound_calls, calls).unwrap()))
            .unwrap();
        let line = "aicortex_outbound_calls_total{host=\"models.example\"} 3";
        assert!(text(&registry).contains(line));
        // A second look reports the same calls, not twice as many.
        assert!(text(&registry).contains(line));
    }
}

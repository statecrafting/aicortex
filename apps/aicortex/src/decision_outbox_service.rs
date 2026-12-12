//! Managed Decision delivery, queue health, and chassis metrics (024 B-7).
#![forbid(unsafe_code)]

use std::{future::Future, sync::OnceLock, time::Duration};

use aicortex_embed::unix_now;
use aicortex_store::{DecisionOutbox, ReadStore};
use prometheus::{IntCounter, IntGauge, Registry};
use rahi_cli::{AppCheck, AppVerdict, ManagedService, PreflightContext, ServiceShutdown};
use rahi_edge::AppState;
use rahi_types::{Error, Result};

use crate::embedding_preflight::ViewStore;

/// Managed service name.
pub const WORKER_NAME: &str = "decision-outbox";
/// Chassis prefixes this name with `app.`.
pub const CHECK_NAME: &str = "decision_outbox";

#[derive(Clone)]
struct Metrics {
    pending: IntGauge,
    failures: IntCounter,
    /// Drain passes that failed on the store, so an outage of the outbox
    /// itself is visible without a preflight run.
    errors: IntCounter,
}

fn metrics(registry: Option<&Registry>) -> Result<Metrics> {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    let metrics = if let Some(metrics) = METRICS.get() {
        metrics
    } else {
        let pending = IntGauge::new(
            "aicortex_decision_outbox_pending",
            "Decisions awaiting ledger delivery",
        )
        .map_err(|_| Error::Config("invalid outbox gauge".to_owned()))?;
        let failures = IntCounter::new(
            "aicortex_decision_append_failures_total",
            "Failed Decision append attempts",
        )
        .map_err(|_| Error::Config("invalid outbox counter".to_owned()))?;
        let errors = IntCounter::new(
            "aicortex_decision_outbox_errors_total",
            "Decision outbox drain passes that failed on the store",
        )
        .map_err(|_| Error::Config("invalid outbox error counter".to_owned()))?;
        METRICS.get_or_init(|| Metrics {
            pending,
            failures,
            errors,
        })
    };
    if let Some(registry) = registry {
        // Repeated composition reuses these same collectors, as search does.
        let _ = registry.register(Box::new(metrics.pending.clone()));
        let _ = registry.register(Box::new(metrics.failures.clone()));
        let _ = registry.register(Box::new(metrics.errors.clone()));
    }
    Ok(metrics.clone())
}

/// Compose the service with the chassis stop signal.
///
/// # Errors
/// Invalid metric configuration.
pub fn compose(state: &AppState, shutdown: &ServiceShutdown) -> Result<Vec<ManagedService>> {
    let signal = shutdown.clone();
    build(state.clone(), move || {
        let signal = signal.clone();
        async move { signal.cancelled().await }
    })
}

/// Build a service over the existing store and ledger handles.
///
/// # Errors
/// Invalid metric configuration.
pub fn build<S, Fut>(state: AppState, stop: S) -> Result<Vec<ManagedService>>
where
    S: Fn() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let obs = rahi_edge::obs::current();
    let metrics = metrics(obs.as_ref().map(|obs| obs.metrics().registry()))?;
    Ok(vec![ManagedService::new(
        WORKER_NAME,
        work(state, metrics, stop),
    )])
}

async fn work<S, Fut>(state: AppState, metrics: Metrics, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let busy = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            result = async {
                let drained = DecisionOutbox::drain(state.store(), state.ledger(), unix_now(), 100).await?;
                metrics.failures.inc_by(drained.retried + drained.dead);
                let status = DecisionOutbox::status(state.store()).await?;
                metrics.pending.set(status.pending);
                Ok::<bool, Error>(status.pending > 0)
            } => result,
        };
        if busy.is_err() {
            metrics.errors.inc();
        }
        let delay = if matches!(busy, Ok(true)) { 1 } else { 5 };
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(Duration::from_secs(delay)) => {}
        }
    }
}

/// The read-only deployment preflight check.
#[must_use]
pub fn check() -> AppCheck {
    AppCheck::new(CHECK_NAME, |context: PreflightContext| async move {
        verdict(&ViewStore::new(context.store().clone())).await
    })
}

/// Summarize queue health without returning any Decision contents.
pub async fn verdict(store: &impl ReadStore) -> AppVerdict {
    match DecisionOutbox::status(store).await {
        Err(_) => AppVerdict::fail("cannot read Decision outbox state"),
        Ok(status) => {
            let summary = format!(
                "{} pending, {} dead, oldest pending {} seconds",
                status.pending, status.dead, status.oldest_pending_age_secs
            );
            if status.dead > 0 || status.oldest_pending_age_secs > 15 * 60 {
                AppVerdict::warn(summary)
            } else {
                AppVerdict::pass(summary)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_metrics_are_registered_and_repeated_composition_reuses_them() -> Result<()> {
        let registry = Registry::new();
        let first = metrics(Some(&registry))?;
        first.pending.set(3);
        first.failures.inc_by(2);
        let second = metrics(Some(&registry))?;
        assert_eq!(second.pending.get(), 3);
        assert_eq!(second.failures.get(), first.failures.get());
        let names: Vec<_> = registry
            .gather()
            .into_iter()
            .map(|metric| metric.name().to_owned())
            .collect();
        assert!(
            names
                .iter()
                .any(|name| name == "aicortex_decision_outbox_pending")
        );
        assert!(
            names
                .iter()
                .any(|name| name == "aicortex_decision_append_failures_total")
        );
        Ok(())
    }
}

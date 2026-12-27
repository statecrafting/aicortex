//! Managed removal of captured queries whose window ended (spec 040 B-11, D-29).
#![forbid(unsafe_code)]

use std::{future::Future, sync::OnceLock, time::Duration};

use aicortex_embed::unix_now;
use aicortex_store::query_capture::{PURGE_ROWS, QueryCaptureRepo};
use prometheus::{IntCounter, Registry};
use rahi_cli::{ManagedService, ServiceShutdown};
use rahi_edge::AppState;
use rahi_store::StoreHandle;
use rahi_types::{Error, Result};

/// Managed service name.
pub const WORKER_NAME: &str = "query-capture";

/// Seconds between passes when nothing is left over.
const IDLE_SECS: u64 = 60;

#[derive(Clone)]
struct Metrics {
    expired: IntCounter,
    errors: IntCounter,
}

fn metrics(registry: Option<&Registry>) -> Result<Metrics> {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    let metrics = if let Some(metrics) = METRICS.get() {
        metrics
    } else {
        let expired = IntCounter::new(
            "aicortex_query_capture_expired_total",
            "Captured queries removed at the end of their window",
        )
        .map_err(|_| Error::Config("invalid captured query counter".to_owned()))?;
        let errors = IntCounter::new(
            "aicortex_query_capture_errors_total",
            "Failed passes over the expired captured queries",
        )
        .map_err(|_| Error::Config("invalid captured query error counter".to_owned()))?;
        METRICS.get_or_init(|| Metrics { expired, errors })
    };
    if let Some(registry) = registry {
        // Repeated composition reuses these same collectors.
        let _ = registry.register(Box::new(metrics.expired.clone()));
        let _ = registry.register(Box::new(metrics.errors.clone()));
    }
    Ok(metrics.clone())
}

/// Compose the service with the chassis stop signal.
///
/// # Errors
/// Invalid metric configuration.
pub fn compose(state: &AppState, shutdown: &ServiceShutdown) -> Result<Vec<ManagedService>> {
    let obs = rahi_edge::obs::current();
    metrics(obs.as_ref().map(|obs| obs.metrics().registry()))?;
    let (store, signal) = (state.store().clone(), shutdown.clone());
    let stop = move || {
        let signal = signal.clone();
        async move { signal.cancelled().await }
    };
    Ok(vec![ManagedService::new(WORKER_NAME, work(store, stop))])
}

/// Remove expired queries until stopped, including during a pass or a sleep.
///
/// Every node runs it: a pass is one bounded deletion of rows no read shows any
/// more, so two at once only share the work.
///
/// # Errors
/// Invalid metric configuration. A failed pass is counted and tried again.
pub async fn work<S, Fut>(store: StoreHandle, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    let metrics = metrics(None)?;
    loop {
        let result = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            result = QueryCaptureRepo::purge(&store, unix_now()) => result,
        };
        let removed = result.unwrap_or_else(|_| {
            metrics.errors.inc();
            0
        });
        metrics.expired.inc_by(removed);
        let delay = if removed >= u64::from(PURGE_ROWS) {
            1
        } else {
            IDLE_SECS
        };
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(Duration::from_secs(delay)) => {}
        }
    }
}

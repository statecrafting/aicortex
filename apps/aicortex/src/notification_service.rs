//! Publishing what the writes staged in the outbox (spec 012 D-13).
//!
//! A write stages a notice of itself in its own transaction, and the chassis leaves
//! it to the application to run the loop that publishes it. A notice names a kind, a
//! scope, a resource and a revision and carries nothing of what they hold. It is a
//! hint: whoever gets one reads the store, so getting it late or twice is safe.
#![forbid(unsafe_code)]

use std::{
    future::Future,
    sync::OnceLock,
    time::{Duration, Instant},
};

use aicortex_store::ReadStore;
use prometheus::{IntCounter, IntGauge, Registry};
use rahi_cli::{AppCheck, AppVerdict, ManagedService, PreflightContext, ServiceShutdown};
use rahi_edge::AppState;
use rahi_store::{Outbox, StoreHandle};
use rahi_types::{Error, Result};
use serde::Deserialize;

use crate::embedding_preflight::ViewStore;

/// Managed service name.
pub const WORKER_NAME: &str = "notifications";
/// Chassis prefixes this name with `app.`.
pub const CHECK_NAME: &str = "notifications";
/// How many notices one transaction removes. A pass takes as many batches as there
/// are.
pub const BATCH: usize = 200;

/// Between two passes.
const INTERVAL: Duration = Duration::from_secs(5);
/// Between two passes that also count what they leave.
const COUNTED: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Metrics {
    waiting: IntGauge,
    stuck: IntGauge,
    errors: IntCounter,
}

fn metrics(registry: Option<&Registry>) -> Result<Metrics> {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    let invalid = |_| Error::Config("invalid notification metric".to_owned());
    let metrics = if let Some(metrics) = METRICS.get() {
        metrics
    } else {
        let waiting = IntGauge::new(
            "aicortex_notifications_waiting",
            "Notices that were left unpublished at the last count, one each minute",
        )
        .map_err(invalid)?;
        let stuck = IntGauge::new(
            "aicortex_notifications_stuck",
            "1 when two counts in a row, a minute apart, found the same notice first",
        )
        .map_err(invalid)?;
        let errors = IntCounter::new(
            "aicortex_notifications_errors_total",
            "Passes over the notices that failed",
        )
        .map_err(invalid)?;
        METRICS.get_or_init(|| Metrics {
            waiting,
            stuck,
            errors,
        })
    };
    if let Some(registry) = registry {
        // Repeated composition reuses these same collectors.
        let _ = registry.register(Box::new(metrics.waiting.clone()));
        let _ = registry.register(Box::new(metrics.stuck.clone()));
        let _ = registry.register(Box::new(metrics.errors.clone()));
    }
    Ok(metrics.clone())
}

/// What is in the outbox. The table keeps no time, so not since when.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Waiting {
    /// How many notices.
    pub count: i64,
    /// The id of the first one.
    pub first: Option<i64>,
}

impl Waiting {
    /// Count what waits.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn read(store: &impl ReadStore) -> Result<Self> {
        let rows: Vec<Self> = store
            .query_consistent(
                "SELECT COUNT(*) AS count, MIN(id) AS first FROM outbox",
                Vec::new(),
            )
            .await?;
        Ok(rows.into_iter().next().unwrap_or_default())
    }
}

/// What one pass that counts came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
    /// Whether it ended in an error, which leaves the notices it did not remove.
    pub failed: bool,
    /// What it left.
    pub left: Waiting,
}

/// Publish everything that waits, in its order, and remove it. With nothing there
/// this is one query.
///
/// # Errors
///
/// The store's error, which leaves the notices that it did not remove.
pub async fn publish(store: &StoreHandle) -> Result<()> {
    while Outbox::drain(store, BATCH).await? >= BATCH {}
    Ok(())
}

/// [`publish`], and count what is left.
///
/// # Errors
///
/// The store's error when what is left cannot be counted.
pub async fn pass(store: &StoreHandle) -> Result<Pass> {
    let failed = publish(store).await.is_err();
    let left = Waiting::read(store).await?;
    Ok(Pass { failed, left })
}

/// Compose the service with the chassis stop signal.
///
/// # Errors
///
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

/// Make a pass every few seconds until stopped, and count once a minute. Every node
/// runs it: two passes at once publish some notices twice, which is safe.
///
/// # Errors
///
/// Invalid metric configuration. A failed pass is counted and tried again.
pub async fn work<S, Fut>(store: StoreHandle, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    let metrics = metrics(None)?;
    let mut before = None;
    let mut counted: Option<Instant> = None;
    loop {
        let counts = counted.is_none_or(|at| at.elapsed() >= COUNTED);
        let one = async {
            if counts {
                pass(&store)
                    .await
                    .map(|done| (done.failed, Some(done.left)))
            } else {
                publish(&store).await.map(|()| (false, None))
            }
        };
        let done = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            done = one => done,
        };
        if done.as_ref().map_or(true, |(failed, _)| *failed) {
            metrics.errors.inc();
        }
        if let Ok((_, Some(left))) = done {
            counted = Some(Instant::now());
            metrics.waiting.set(left.count);
            let stuck = left.first.is_some() && left.first == before;
            metrics.stuck.set(i64::from(stuck));
            before = left.first;
        }
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(INTERVAL) => {}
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

/// How many notices wait. It is no warning: a cell that is not serving publishes
/// none, and the first pass of the next start takes them all.
pub async fn verdict(store: &impl ReadStore) -> AppVerdict {
    match Waiting::read(store).await {
        Err(_) => AppVerdict::fail("cannot read the outbox"),
        Ok(waiting) => AppVerdict::pass(format!("{} waiting", waiting.count)),
    }
}

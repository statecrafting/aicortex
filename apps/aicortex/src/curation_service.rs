//! The managed service that runs the curation schedule (spec 034 B-1, D-40),
//! and after each round takes the ids of erased memories out of stored recall
//! traces (018 B-6).
#![forbid(unsafe_code)]

use std::{future::Future, sync::OnceLock, time::Duration};

use aicortex_api::Events;
use aicortex_curate::schedule::{Round, Scheduler};
use aicortex_embed::unix_now;
use aicortex_store::recall_trace_table::{self, TracePass};
use prometheus::{IntCounter, Registry};
use rahi_cli::{ManagedService, ServiceShutdown};
use rahi_edge::AppState;
use rahi_store::StoreHandle;
use rahi_types::{Error, Result};

/// Managed service name.
pub const WORKER_NAME: &str = "curation-schedule";

/// Seconds between rounds when nothing is left to do now.
const IDLE_SECS: u64 = 300;

#[derive(Clone)]
struct Metrics {
    runs: IntCounter,
    errors: IntCounter,
    traces: IntCounter,
}

fn metrics(registry: Option<&Registry>) -> Result<Metrics> {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    let metrics = if let Some(metrics) = METRICS.get() {
        metrics
    } else {
        let counter = |name: &str, help: &str| {
            IntCounter::new(name, help)
                .map_err(|_| Error::Config(format!("invalid curation counter {name}")))
        };
        let runs = counter("aicortex_curation_runs_total", "Curation runs that ended")?;
        let errors = counter(
            "aicortex_curation_errors_total",
            "Failed curation passes, scopes or rounds, and failed passes over recall traces",
        )?;
        let traces = counter(
            "aicortex_recall_trace_cleared_total",
            "Stored recall traces that lost the id of an erased memory, or were removed",
        )?;
        METRICS.get_or_init(|| Metrics {
            runs,
            errors,
            traces,
        })
    };
    if let Some(registry) = registry {
        let _ = registry.register(Box::new(metrics.runs.clone()));
        let _ = registry.register(Box::new(metrics.errors.clone()));
        let _ = registry.register(Box::new(metrics.traces.clone()));
    }
    Ok(metrics.clone())
}

/// Compose the service with the chassis stop signal.
///
/// # Errors
/// Invalid metric configuration.
pub fn compose(
    state: &AppState,
    shutdown: &ServiceShutdown,
    events: Events,
) -> Result<Vec<ManagedService>> {
    let signal = shutdown.clone();
    let stop = move || {
        let signal = signal.clone();
        async move { signal.cancelled().await }
    };
    let obs = rahi_edge::obs::current();
    metrics(obs.as_ref().map(|obs| obs.metrics().registry()))?;
    let work = work(state.store().clone(), events, stop);
    Ok(vec![ManagedService::new(WORKER_NAME, work)])
}

/// Seconds until the next round: 1 when this one left work, unless something
/// failed, so what fails every time is not tried every second.
const fn delay(round: &Round) -> u64 {
    if round.more && round.failed == 0 {
        1
    } else {
        IDLE_SECS
    }
}

/// Count the stored traces a pass changed or removed; one it only listed is not.
fn count(metrics: &Metrics, pass: &TracePass) {
    metrics.traces.inc_by(pass.cleared + pass.removed);
}

/// Pass over the stored recall traces until nothing is left to do.
async fn clear_traces(store: &StoreHandle, metrics: &Metrics) -> Result<()> {
    loop {
        let pass = recall_trace_table::remove_erased(store).await?;
        count(metrics, &pass);
        if !pass.is_full() {
            return Ok(());
        }
    }
}

/// Run rounds until stopped, also during a round or a pause. What a stopped
/// pass committed stays, and the next one does the rest (034 FR-006).
///
/// # Errors
/// Invalid metric configuration. A round that fails is counted and tried again.
pub async fn work<S, Fut>(store: StoreHandle, events: Events, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    let metrics = metrics(None)?;
    let mut schedule = Scheduler::new(events);
    loop {
        let round = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            round = schedule.round(&store, unix_now) => round,
        };
        let pause = if let Ok(round) = round {
            metrics.runs.inc_by(u64::from(round.ran));
            metrics.errors.inc_by(u64::from(round.failed));
            delay(&round)
        } else {
            metrics.errors.inc();
            IDLE_SECS
        };
        let cleared = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            cleared = clear_traces(&store, &metrics) => cleared,
        };
        if cleared.is_err() {
            metrics.errors.inc();
        }
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(Duration::from_secs(pause)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_round_that_failed_somewhere_waits_at_the_idle_pace() {
        let round = |more, failed| Round {
            ran: 1,
            failed,
            more,
        };
        assert_eq!(delay(&round(true, 0)), 1);
        assert_eq!(delay(&round(true, 1)), IDLE_SECS);
        assert_eq!(delay(&round(false, 0)), IDLE_SECS);
    }

    #[test]
    fn a_trace_that_was_changed_or_removed_is_counted() -> Result<()> {
        let metrics = metrics(None)?;
        let before = metrics.traces.get();
        let pass = TracePass {
            removed: 2,
            listed: 7,
            cleared: 3,
        };
        count(&metrics, &pass);
        assert_eq!(metrics.traces.get() - before, 5);
        Ok(())
    }

    #[test]
    fn the_metrics_are_registered() -> Result<()> {
        let registry = Registry::new();
        metrics(Some(&registry))?;
        metrics(Some(&registry))?;
        let names = registry.gather();
        assert_eq!(names.len(), 3);
        Ok(())
    }
}

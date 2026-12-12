//! Managed promotion expiry (spec 023 B-7, D-8).
#![forbid(unsafe_code)]

use std::{future::Future, sync::OnceLock, time::Duration};

use aicortex_curate::Promoter;
use aicortex_embed::unix_now;
use aicortex_store::ScopeRepo;
use prometheus::{IntCounter, Registry};
use rahi_cli::{ManagedService, ServiceShutdown};
use rahi_edge::AppState;
use rahi_types::{Error, Result, UnixSeconds};

/// Managed service name.
pub const WORKER_NAME: &str = "promotion-expiry";
const MAX_SCOPES: u32 = 100;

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
            "aicortex_promotion_expired_total",
            "Promotions returned to assertion grade at their review date",
        )
        .map_err(|_| Error::Config("invalid promotion expiry counter".to_owned()))?;
        let errors = IntCounter::new(
            "aicortex_promotion_expiry_errors_total",
            "Failed promotion expiry passes or scopes",
        )
        .map_err(|_| Error::Config("invalid promotion expiry error counter".to_owned()))?;
        METRICS.get_or_init(|| Metrics { expired, errors })
    };
    if let Some(registry) = registry {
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
    metrics(obs.as_ref().map(|obs| obs.metrics().registry()))?;
    Ok(vec![ManagedService::new(WORKER_NAME, work(state, stop))])
}

struct Pass {
    expired: usize,
    scope_limit: bool,
    failed: usize,
}

impl Pass {
    /// Seconds until the next pass: 1 when this pass made progress, or
    /// filled its scope limit without a failure, else 60, so a scope that
    /// fails on every pass is retried at the idle pace, not every second.
    const fn delay(&self) -> u64 {
        if self.expired > 0 || (self.scope_limit && self.failed == 0) {
            1
        } else {
            60
        }
    }
}

async fn run_pass(state: &AppState, now: UnixSeconds) -> Result<Pass> {
    let metrics = metrics(None)?;
    let scopes = match Promoter::due_scopes(state.store(), now, MAX_SCOPES).await {
        Ok(scopes) => scopes,
        Err(error) => {
            metrics.errors.inc();
            return Err(error);
        }
    };
    let mut pass = Pass {
        expired: 0,
        scope_limit: scopes.len() == MAX_SCOPES as usize,
        failed: 0,
    };
    let promoter = Promoter::new(state.store(), state.ledger());
    for id in scopes {
        let scope = match ScopeRepo::by_id(state.store(), &id).await {
            Ok(Some(row)) => row.scope,
            Ok(None) | Err(_) => {
                metrics.errors.inc();
                pass.failed += 1;
                continue;
            }
        };
        match promoter.expire_due(&scope, now).await {
            Ok(lapsed) => {
                pass.expired += lapsed.len();
                metrics.expired.inc_by(lapsed.len() as u64);
            }
            Err(_) => {
                metrics.errors.inc();
                pass.failed += 1;
            }
        }
    }
    Ok(pass)
}

/// Expire one bounded batch across due scopes using the supplied clock.
///
/// Failed scopes are counted and skipped so other scopes still progress.
/// Returns the number of promotions returned to assertion grade.
///
/// # Errors
/// Invalid metric configuration or failure to list due scopes.
pub async fn run_once(state: &AppState, now: UnixSeconds) -> Result<usize> {
    Ok(run_pass(state, now).await?.expired)
}

/// Drive bounded expiry passes until stopped, including during a pass or sleep.
///
/// # Errors
/// Pass errors are counted and retried instead of terminating the service.
pub async fn work<S, Fut>(state: AppState, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let result = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            result = run_pass(&state, unix_now()) => result,
        };
        let delay = result.map_or(60, |pass| pass.delay());
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(Duration::from_secs(delay)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_batch_of_failing_scopes_waits_at_the_idle_pace() {
        let pass = |expired, scope_limit, failed| Pass {
            expired,
            scope_limit,
            failed,
        };
        assert_eq!(pass(0, true, 100).delay(), 60);
        assert_eq!(pass(0, true, 0).delay(), 1);
        assert_eq!(pass(3, true, 5).delay(), 1);
        assert_eq!(pass(0, false, 0).delay(), 60);
    }

    #[test]
    fn both_metrics_are_registered_and_repeated_composition_reuses_them() -> Result<()> {
        let registry = Registry::new();
        let first = metrics(Some(&registry))?;
        first.expired.inc_by(2);
        first.errors.inc();
        let second = metrics(Some(&registry))?;
        assert_eq!(second.expired.get(), first.expired.get());
        assert_eq!(second.errors.get(), first.errors.get());
        let names: Vec<_> = registry
            .gather()
            .into_iter()
            .map(|metric| metric.name().to_owned())
            .collect();
        assert_eq!(names.len(), 2);
        assert!(
            names
                .iter()
                .any(|name| name == "aicortex_promotion_expired_total")
        );
        assert!(
            names
                .iter()
                .any(|name| name == "aicortex_promotion_expiry_errors_total")
        );
        Ok(())
    }
}

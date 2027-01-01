//! What the product adds to the chassis's `/readyz` (spec 043 B-6, D-20).
//!
//! Two checks. A failing one is named under `degraded`, in the log and in the
//! gauge `rahi_cell_readiness`; the answer stays 200. The schema has no check
//! here, because the chassis itself answers 503 when the store is ahead of it.
//!
//! `/readyz` asks for no sign-in, so a check makes no outbound call and starts
//! no walk over the scopes: the dead letters are those that this module's service
//! counted last.

#![forbid(unsafe_code)]

use std::{
    future::Future,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use aicortex_embed::{EmbeddingConfig, ModelRegistry, ModelRevision};
use aicortex_store::actionable_dead_letters;
use prometheus::{IntGauge, Registry};
use rahi_cli::{ManagedService, ServiceShutdown};
use rahi_edge::{AppState, probes::CellReadiness};
use rahi_store::StoreHandle;
use rahi_types::{EnvReader, Error, Result};

use crate::{
    embedding_preflight::absent_artifacts, embedding_service::usable,
    graph_service::EXTRACTOR_VERSION,
};

/// The check of the active embedding model.
pub const MODEL_CHECK: &str = "embedding_model";
/// The check of the work that used up its attempts.
pub const DEAD_LETTER_CHECK: &str = "dead_letters";
/// The name of the service that counts the dead letters.
pub const COLLECTOR_NAME: &str = "dead-letter-metrics";

/// How long the last whole count of the dead letters may be relied on.
pub const COUNT_VALID_FOR: Duration = Duration::from_secs(300);
/// How often the dead letters are counted.
const INTERVAL: Duration = Duration::from_secs(30);
/// How long one count may walk the scopes.
const BUDGET: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct Counted {
    dead: u64,
    /// When every scope was last read; before the first time, the start.
    whole: Instant,
}

/// The dead letters an operator can put back, as they were counted last.
#[derive(Clone, Debug)]
pub struct DeadLetterCount(Arc<Mutex<Counted>>);

impl DeadLetterCount {
    /// Nothing counted yet, at `start`.
    #[must_use]
    pub fn new(start: Instant) -> Self {
        Self(Arc::new(Mutex::new(Counted {
            dead: 0,
            whole: start,
        })))
    }

    /// Keep what one count found at `now`.
    ///
    /// A count that did not reach every scope is a lower bound. One that found
    /// none says nothing, so the earlier result stays, and only a whole count
    /// renews the time a result is valid for.
    pub fn record(&self, dead: u64, whole: bool, now: Instant) {
        let mut counted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if whole || dead > 0 {
            counted.dead = dead;
        }
        if whole {
            counted.whole = now;
        }
    }

    /// Whether there is known to be no dead letter at `now`.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when there is one, or when no count has reached
    /// every scope for [`COUNT_VALID_FOR`].
    pub fn verdict(&self, now: Instant) -> Result<()> {
        let counted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if counted.dead > 0 {
            return Err(Error::Validation(format!(
                "{} dead letter(s) require operator attention",
                counted.dead
            )));
        }
        if now.saturating_duration_since(counted.whole) > COUNT_VALID_FOR {
            return Err(Error::Validation(format!(
                "the dead letters were not counted in every scope for {} seconds",
                COUNT_VALID_FOR.as_secs()
            )));
        }
        Ok(())
    }
}

/// The dead letters of this process's deployment.
fn dead_letters() -> &'static DeadLetterCount {
    static COUNT: OnceLock<DeadLetterCount> = OnceLock::new();
    COUNT.get_or_init(|| DeadLetterCount::new(Instant::now()))
}

/// Whether this process can make the vectors of the active model.
///
/// Without an active model there is nothing to resolve: the default image has
/// none, and `preflight` says so when memories wait for one.
///
/// # Errors
///
/// [`Error::Config`] when the process is configured for no model or another
/// one; [`Error::NotFound`] when a file of a local model is absent.
pub fn model_verdict(config: &EmbeddingConfig, active: Option<&ModelRevision>) -> Result<()> {
    let Some(active) = active else {
        return Ok(());
    };
    if !usable(config, active) {
        return Err(Error::Config(format!(
            "this process is not configured to serve the active embedding model {}",
            active.model_id.as_str()
        )));
    }
    if let Some(absent) = absent_artifacts(config).first() {
        return Err(Error::NotFound(format!(
            "a file of the active embedding model is absent: {}",
            absent.path.display()
        )));
    }
    Ok(())
}

/// The checks the cell declares.
pub fn checks(state: &AppState, env: &impl EnvReader) -> Vec<CellReadiness> {
    // `serve` refuses a configuration that cannot be read when it composes the
    // services, so the error is never the lasting answer here.
    let config = EmbeddingConfig::from_env(env)
        .map(Arc::new)
        .map_err(|error| error.to_string());
    let store = state.store().clone();
    let counted = dead_letters();
    vec![
        CellReadiness::new(MODEL_CHECK, move || {
            let (config, store) = (config.clone(), store.clone());
            async move {
                let config = config.map_err(Error::Config)?;
                model_verdict(&config, ModelRegistry::active(&store).await?.as_ref())
            }
        }),
        CellReadiness::new(DEAD_LETTER_CHECK, move || async move {
            counted.verdict(Instant::now())
        }),
    ]
}

/// The extraction gauges.
#[derive(Clone, Debug)]
struct Gauges {
    dead: IntGauge,
    partial: IntGauge,
}

impl Gauges {
    fn new() -> Result<Self> {
        let gauge =
            |name, help| IntGauge::new(name, help).map_err(|e| Error::Config(e.to_string()));
        Ok(Self {
            dead: gauge(
                "aicortex_extraction_dead_letters",
                "Extraction work of the running extractor that exhausted its attempts, across all scopes",
            )?,
            partial: gauge(
                "aicortex_extraction_partial",
                "1 when the last count ran out of time, so the extraction gauge is a lower bound",
            )?,
        })
    }

    fn register(&self, registry: &Registry) -> Result<()> {
        for gauge in [&self.dead, &self.partial] {
            registry
                .register(Box::new(gauge.clone()))
                .map_err(|e| Error::Config(e.to_string()))?;
        }
        Ok(())
    }
}

/// The service that counts the dead letters, for the check and the extraction gauge.
///
/// # Errors
///
/// [`Error::Config`] when a metric's name is taken.
pub fn compose(state: &AppState, shutdown: &ServiceShutdown) -> Result<Vec<ManagedService>> {
    let gauges = Gauges::new()?;
    if let Some(obs) = rahi_edge::obs::current() {
        gauges.register(obs.metrics().registry())?;
    }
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

/// Count until `stop` resolves. A failed count leaves the last values, and the
/// check fails once they are too old.
async fn collect<S, Fut>(store: StoreHandle, gauges: Gauges, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let counted = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            counted = actionable_dead_letters(&store, EXTRACTOR_VERSION, BUDGET) => counted,
        };
        if let Ok((dead, whole)) = counted {
            gauges
                .dead
                .set(i64::try_from(dead.extraction).unwrap_or(i64::MAX));
            gauges.partial.set(i64::from(!whole));
            let all = dead.embedding.saturating_add(dead.extraction);
            dead_letters().record(all, whole, Instant::now());
        }
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(INTERVAL) => {}
        }
    }
}

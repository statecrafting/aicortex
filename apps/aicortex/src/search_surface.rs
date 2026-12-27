//! What the cell hands `POST /search` (spec 018 B-2, B-9, 020 D-19).
//!
//! The API crate links no model and no metrics registry, so what a search needs
//! from the process is supplied here: a query embedder built from the same
//! embedding configuration the worker reads, a counter of truncated result sets
//! and the time each channel took (043 B-5) on the chassis's metrics registry,
//! and what the deployment adds to the
//! capture of queries (040 B-11).
//!
//! A deployment with no provider, or with a remote one (this build links no
//! remote transport, 015 D-27), searches without the vector channel and the
//! trace says why. The local provider boots on the first query, not at
//! startup, and a failed boot is retried by the next query, so a model whose
//! artifacts are still being fetched does not wedge search.

#![forbid(unsafe_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use aicortex_api::{CaptureOutcome, Channel, QueryCapture, QueryEmbedder, Search};
use aicortex_embed::{
    ConfiguredProvider, EmbeddingConfig, EmbeddingProvider, ModelId, NoTransport, Vector,
};
use aicortex_store::ScrubPattern;
use prometheus::{HistogramOpts, HistogramVec, IntCounter, IntCounterVec, Opts, Registry};
use rahi_types::{EnvReader, Error, Sub};

/// The counter of result sets a channel's budget cut short (018 B-9).
pub const TRUNCATED_TOTAL: &str = "aicortex_recall_truncated_total";

/// The counter of queries offered by scopes that keep them (040 B-11), by
/// outcome: `kept`, `credential` or `failed`.
pub const CAPTURED_TOTAL: &str = "aicortex_query_capture_total";

/// The time each recall channel took, by channel (043 B-5).
pub const CHANNEL_SECONDS: &str = "aicortex_recall_channel_seconds";

/// Its buckets, up to and past the default budget of a search.
const CHANNEL_BUCKETS: [f64; 11] = [
    0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5,
];

/// The variable that names the deployment's own scrub patterns, separated by
/// semicolons (040 D-29).
pub const SCRUB_PATTERNS: &str = "AICORTEX_QUERY_SCRUB_PATTERNS";

/// The most patterns a deployment adds. Each is tried at every place of a query.
const MAX_SCRUB_PATTERNS: usize = 64;

/// The subject recorded against provider boot.
const ACTOR: &str = "aicortex-search";

type Booted = Arc<ConfiguredProvider<NoTransport>>;

/// The local provider, booted on first use.
struct LocalQueryEmbedder {
    config: EmbeddingConfig,
    id: ModelId,
    dims: u16,
    normalized: bool,
    booted: Mutex<Option<Booted>>,
}

impl LocalQueryEmbedder {
    async fn provider(&self) -> Result<Booted, Error> {
        if let Some(provider) = self
            .booted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return Ok(provider);
        }
        // Booted outside the lock: two first queries may both boot, and the
        // second one's provider is dropped.
        let provider = self
            .config
            .boot(None, &Sub::new(ACTOR), NoTransport)
            .await?
            .ok_or_else(|| Error::Config("no embedding provider is configured".to_owned()))?;
        let mut slot = self.booted.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Arc::clone(slot.get_or_insert_with(|| Arc::new(provider))))
    }
}

impl QueryEmbedder for LocalQueryEmbedder {
    fn id(&self) -> ModelId {
        self.id.clone()
    }

    fn dims(&self) -> u16 {
        self.dims
    }

    fn normalized(&self) -> bool {
        self.normalized
    }

    fn embed<'a>(
        &'a self,
        text: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vector, Error>> + Send + 'a>> {
        Box::pin(async move {
            let provider = self.provider().await?;
            provider
                .embed(&[text])
                .await?
                .pop()
                .ok_or_else(|| Error::Integrity("the provider returned no vector".to_owned()))
        })
    }
}

/// The query embedder `config` calls for, when this build can serve one.
fn embedder(config: EmbeddingConfig) -> Option<Arc<dyn QueryEmbedder>> {
    let shape = match &config {
        EmbeddingConfig::Local(_) => config.shape()?.clone(),
        EmbeddingConfig::Disabled | EmbeddingConfig::Remote(_) => return None,
    };
    Some(Arc::new(LocalQueryEmbedder {
        config,
        id: shape.id,
        dims: shape.dims,
        normalized: shape.normalized,
        booted: Mutex::new(None),
    }))
}

/// The truncation counter, created and registered once per process.
fn truncated(registry: Option<&Registry>) -> IntCounter {
    static COUNTER: OnceLock<IntCounter> = OnceLock::new();
    COUNTER
        .get_or_init(|| {
            let counter = IntCounter::new(
                TRUNCATED_TOTAL,
                "Search result sets a channel's time budget cut short",
            )
            .unwrap_or_else(|_| unreachable!("the metric name and help are valid"));
            if let Some(registry) = registry {
                // A name already on the registry keeps the counter working
                // unexported rather than failing a route build.
                let _ = registry.register(Box::new(counter.clone()));
            }
            counter
        })
        .clone()
}

/// The channel times, created and registered once per process.
fn channel_seconds(registry: Option<&Registry>) -> HistogramVec {
    static TIMES: OnceLock<HistogramVec> = OnceLock::new();
    TIMES
        .get_or_init(|| {
            let opts = HistogramOpts::new(CHANNEL_SECONDS, "How long each recall channel took")
                .buckets(CHANNEL_BUCKETS.to_vec());
            let times = HistogramVec::new(opts, &["channel"])
                .unwrap_or_else(|_| unreachable!("the metric name and help are valid"));
            for channel in Channel::ALL {
                let _ = times.with_label_values(&[channel.label()]);
            }
            if let Some(registry) = registry {
                let _ = registry.register(Box::new(times.clone()));
            }
            times
        })
        .clone()
}

/// The deployment's own scrub patterns (040 B-11).
///
/// # Errors
///
/// [`Error::Config`] when there are more than 64, or one cannot be read. It
/// names the place of the pattern and does not repeat it.
pub fn scrub_patterns(env: &dyn EnvReader) -> Result<Vec<ScrubPattern>, Error> {
    let Some(value) = env.get(SCRUB_PATTERNS) else {
        return Ok(Vec::new());
    };
    let patterns: Vec<&str> = value.split(';').filter(|part| !part.is_empty()).collect();
    if patterns.len() > MAX_SCRUB_PATTERNS {
        return Err(Error::Config(format!(
            "{SCRUB_PATTERNS} names at most {MAX_SCRUB_PATTERNS} patterns"
        )));
    }
    let read = |(at, pattern): (usize, &&str)| {
        ScrubPattern::parse(pattern).map_err(|error| {
            Error::Config(format!("{SCRUB_PATTERNS}, pattern {}: {error}", at + 1))
        })
    };
    patterns.iter().enumerate().map(read).collect()
}

/// The capture counter, created and registered once per process.
fn captured(registry: Option<&Registry>) -> IntCounterVec {
    static COUNTER: OnceLock<IntCounterVec> = OnceLock::new();
    COUNTER
        .get_or_init(|| {
            let counter = IntCounterVec::new(
                Opts::new(
                    CAPTURED_TOTAL,
                    "Queries offered by scopes that keep them, by outcome",
                ),
                &["outcome"],
            )
            .unwrap_or_else(|_| unreachable!("the metric name and help are valid"));
            if let Some(registry) = registry {
                let _ = registry.register(Box::new(counter.clone()));
            }
            counter
        })
        .clone()
}

/// How this process captures queries. `serve` refuses to start on patterns that
/// cannot be read, so the empty list here never keeps a query of a deployment
/// that has some.
fn capture(env: &dyn EnvReader, registry: Option<&Registry>) -> QueryCapture {
    let counter = captured(registry);
    QueryCapture::new(scrub_patterns(env).unwrap_or_default()).with_hook(Arc::new(move |outcome| {
        let outcome = match outcome {
            CaptureOutcome::Kept => "kept",
            CaptureOutcome::Credential => "credential",
            CaptureOutcome::Failed => "failed",
        };
        counter.with_label_values(&[outcome]).inc();
    }))
}

/// The `POST /search` configuration for this process.
///
/// A malformed embedding configuration is not repeated here: `serve` refuses
/// to start on it when it composes the worker, so search just has no embedder.
#[must_use]
pub fn search(env: &dyn EnvReader) -> Search {
    let obs = rahi_edge::obs::current();
    let registry = obs.as_ref().map(|obs| obs.metrics().registry());
    let counter = truncated(registry);
    let times = channel_seconds(registry);
    let search = Search::default()
        .with_truncation_hook(Arc::new(move || counter.inc()))
        .with_channel_hook(Arc::new(move |channel, took| {
            times
                .with_label_values(&[channel.label()])
                .observe(took.as_secs_f64());
        }))
        .with_query_capture(capture(env, registry));
    match EmbeddingConfig::from_env(env).ok().and_then(embedder) {
        Some(embedder) => search.with_embedder(embedder),
        None => search,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn patterns(value: &str) -> Result<Vec<ScrubPattern>, Error> {
        scrub_patterns(&BTreeMap::from([(SCRUB_PATTERNS, value)]))
    }

    /// 040 B-11, D-29: the deployment's patterns are read in order, and one that
    /// cannot be read is named by its place and not repeated.
    #[test]
    fn a_deployments_scrub_patterns_are_read_or_refused() {
        assert_eq!(scrub_patterns(&BTreeMap::<&str, &str>::new()).unwrap(), []);
        assert_eq!(patterns("").unwrap(), []);
        let read = ["BK-#+", "@@####"].map(|p| ScrubPattern::parse(p).unwrap());
        assert_eq!(patterns("BK-#+;@@####;").unwrap(), read);
        let refused = patterns("BK-#+;internal+").unwrap_err();
        assert!(matches!(refused, Error::Config(_)), "{refused:?}");
        let said = refused.to_string();
        assert!(said.contains("pattern 2"), "{said}");
        assert!(!said.contains("internal"), "{said}");
        let many = vec!["#"; MAX_SCRUB_PATTERNS + 1].join(";");
        assert!(matches!(patterns(&many), Err(Error::Config(_))));
        assert_eq!(patterns(&many[2..]).unwrap().len(), MAX_SCRUB_PATTERNS);
    }
}

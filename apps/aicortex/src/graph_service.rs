//! The extraction service (spec 017 B-7, D-5, D-10).
//!
//! One managed service, `extraction-worker`, owned by `aicortex serve` the
//! way the embedding worker is: it is spawned once, stops on the process's
//! cancellation, and never returns before it. Each pass stages extraction
//! jobs for live memories that have none at the extractor's version, then
//! drains one bounded batch under the extractor's processor, which carries
//! the same retry and dead-letter discipline as embedding. The default
//! extractor is local and deterministic (B-8, D-2), so the service opens no
//! socket and needs no egress.

#![forbid(unsafe_code)]

use std::future::Future;
use std::time::Duration;

use aicortex_embed::unix_now;
use aicortex_graph::{
    ExtractionConfig, ExtractionWorker, Extractor, PatternExtractor, schedule_deployment,
};
use rahi_cli::{ManagedService, ServiceShutdown};
use rahi_edge::AppState;
use rahi_store::StoreHandle;
use rahi_types::Result;

/// The worker's name in stop records.
pub const WORKER_NAME: &str = "extraction-worker";

/// Memories staged per scope in one scheduling pass.
const PER_SCOPE: u32 = 100;

/// The pause after a pass that found nothing to do.
const IDLE: Duration = Duration::from_secs(2);

/// The pause after a pass that failed.
const ERROR_BACKOFF: Duration = Duration::from_secs(5);

/// The services for this process.
///
/// # Errors
///
/// [`rahi_types::Error::Config`] when the worker cannot be bound.
pub fn compose(state: &AppState, shutdown: &ServiceShutdown) -> Result<Vec<ManagedService>> {
    let signal = shutdown.clone();
    let stop = move || {
        let signal = signal.clone();
        async move { signal.cancelled().await }
    };
    build(state.store().clone(), stop)
}

/// The services for a store and a stop signal.
///
/// # Errors
///
/// [`rahi_types::Error::Config`] when the worker cannot be bound.
pub fn build<S, Fut>(store: StoreHandle, stop: S) -> Result<Vec<ManagedService>>
where
    S: Fn() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let worker = ExtractionWorker::new(
        ImportExtractor,
        ExtractionConfig::standard(),
        format!("aicortex-extract-{}", std::process::id()),
    )?;
    Ok(vec![ManagedService::new(
        WORKER_NAME,
        work(worker, store, stop),
    )])
}

/// Stage and drain until `stop` resolves.
///
/// # Errors
///
/// Never; a failed pass is retried after a pause, because the durable queue
/// makes every retry safe.
pub async fn work<E, S, Fut>(worker: ExtractionWorker<E>, store: StoreHandle, stop: S) -> Result<()>
where
    E: Extractor,
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let pass = pass(&worker, &store);
        let busy = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            outcome = pass => outcome,
        };
        let pause = match busy {
            Ok(true) => Duration::ZERO,
            Ok(false) => IDLE,
            Err(_) => ERROR_BACKOFF,
        };
        if pause.is_zero() {
            continue;
        }
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(pause) => {}
        }
    }
}

/// One scheduling pass and one drain. True when either did work.
async fn pass<E: Extractor>(worker: &ExtractionWorker<E>, store: &StoreHandle) -> Result<bool> {
    let now = unix_now();
    let staged = schedule_deployment(store, worker.extractor(), PER_SCOPE, now).await?;
    let drained = worker.drain(store, now).await?;
    Ok(staged > 0 || drained.claimed > 0)
}

/// The cell's extractor: 017's pattern extractor, then 031's wiki links
/// (031 D-11).
///
/// Its version is 2, one above [`PatternExtractor::VERSION`]: the worker
/// skips a memory already extracted at the running version, so reusing 1
/// would leave every memory the pattern extractor already read without its
/// wiki-link edges (017 B-7).
struct ImportExtractor;

/// The version of the cell's extractor, which an import holds the archive's
/// edges to (042 D-35).
pub const EXTRACTOR_VERSION: u32 = 2;

impl Extractor for ImportExtractor {
    fn name(&self) -> &str {
        "pattern-and-wiki-links"
    }
    fn version(&self) -> u32 {
        EXTRACTOR_VERSION
    }
    fn extract(
        &self,
        text: &str,
        known: &[aicortex_graph::KnownEntity],
    ) -> Result<aicortex_graph::Extraction> {
        let mut result = PatternExtractor.extract(text, known)?;
        let links = aicortex_ingest::sources::vault::WikiLinkExtractor.extract(text, known)?;
        result.mentions.extend(links.mentions);
        result.edges.extend(links.edges);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_extractor_includes_pattern_and_wiki_link_proposals() -> Result<()> {
        let text = "# Work\nAlice works at Acme. See [[Planning]].";
        let result = ImportExtractor.extract(text, &[])?;
        let patterns = PatternExtractor.extract(text, &[])?;
        assert!(!patterns.edges.is_empty());
        assert_eq!(result.edges.len(), patterns.edges.len() + 1);
        assert!(
            result
                .edges
                .iter()
                .any(|edge| edge.predicate == "related_to" && edge.subject == "Work")
        );
        Ok(())
    }
}

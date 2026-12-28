//! The runner (spec 040 B-4, D-8): a temporary instance in process, the
//! corpus imported into it, every query recalled.
//!
//! The instance is a single-voter rahi node in a temporary directory,
//! listening on loopback only, under a clock the corpus fixes. Memories go
//! through the write gate and [`Lifecycle`], the two steps `POST /capture`
//! takes; the embedding and extraction workers are drained; then
//! [`Recall`] answers each query. Any step that would quietly shrink what is
//! measured (a refused memory, a failed job, a skipped channel) is an error.
//!
//! Recall reports no time per channel, so a channel's latency is measured as
//! the wall time of a recall restricted to that channel. Those runs happen
//! for latency alone and never touch the quality report.
//!
//! Each result is then delivered once in every evidence unit of 025 (AC-4),
//! with the counter and the token budget that ship.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aicortex_embed::{
    Billing, Embedded, EmbeddingProvider, EmbeddingWorker, ModelId, ModelRegistry, ModelRevision,
    Vector, activate_provider, default_chunker, default_worker_config,
};
use aicortex_gate::{Candidate, Gate, Origin};
use aicortex_graph::{ExtractionConfig, ExtractionWorker, PatternExtractor, schedule};
use aicortex_recall::delivery::{Delivery, DeliveryConfig, DeliveryError, DeliveryRequest};
use aicortex_recall::{Channel, ChannelSet, FixedClock, Query, Recall, RecallConfig, RecallResult};
use aicortex_store::{Captured, Lifecycle, ScopeId};
use aicortex_types::{
    Actor, ActorId, AicortexTime, Importance, MemoryBody, MemoryId, MemoryParts, Provenance, Scope,
    SourceRef, SourceSystem, TrustClass,
};
use rahi_store::{
    EncKey, EncKeys, Envelope, Store, StoreConfig, StoreHandle, StoreSecrets, TxnBuilder,
};
use rahi_types::{Error, Revision, Sub, UnixSeconds};

use crate::corpus::{Corpus, CorpusMemory};
use crate::metrics::{Grades, Latency, QueryScores, Summary};
use crate::report::{Evidence, LatencyReport, Quality, QueryResult, UNITS};

/// The one subject that owns the corpus, and the name of every actor,
/// source, and lease holder of a run.
const ACTOR: &str = "aicortex-eval";

/// How long after the newest memory the clock stands: one day.
const CLOCK_AFTER_NEWEST_SECS: u64 = 24 * 60 * 60;

/// A recall configuration to evaluate, and how it is asked.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    /// Its name, which is also its baseline's file name.
    pub name: String,
    /// Weights and the other parameters of 018.
    pub recall: RecallConfig,
    /// Results asked for per query. At least 20, for recall at 20.
    pub k: usize,
    /// The budget of one query's channels (018 B-9). Large, so that a slow
    /// machine does not truncate a result and change the quality report.
    pub channel_budget: Duration,
    /// How long a whole run may take (FR-004).
    pub time_budget: Duration,
}

impl Profile {
    /// Recall as it ships.
    #[must_use]
    pub fn standard() -> Self {
        Self {
            name: "default".to_owned(),
            recall: RecallConfig::default(),
            k: 20,
            channel_budget: Duration::from_secs(600),
            time_budget: Duration::from_secs(300),
        }
    }

    /// The built-in profile called `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Some(Self::standard()).filter(|profile| profile.name == name)
    }
}

/// What one run measured.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// The deterministic part.
    pub quality: Quality,
    /// The part that differs every time (D-9).
    pub latency: LatencyReport,
}

/// Load `corpus` into a temporary instance, recall every query under
/// `profile` with vectors from `provider`, and score the results.
///
/// The future needs a multi-thread tokio runtime, as the store does.
///
/// # Errors
///
/// Store errors; [`Error::Validation`] when the gate does not admit a memory
/// or capture merges two; [`Error::Integrity`] when embedding or extraction
/// does not finish, or a channel does not run.
pub async fn run<P: EmbeddingProvider>(
    corpus: &Corpus,
    corpus_name: &str,
    profile: &Profile,
    provider: P,
) -> Result<Run, Error> {
    let started = Instant::now();
    let node = Node::open().await?;
    let outcome = measure(&node.store.handle(), corpus, profile, Shared::new(provider)).await;
    // The node is stopped on the error path too, before its directory goes.
    let stopped = node.store.shutdown().await;
    drop(node.dir);
    let measured = outcome?;
    stopped?;
    Ok(Run {
        quality: Quality {
            corpus: corpus_name.to_owned(),
            profile: profile.name.clone(),
            k: profile.k,
            model: measured.model,
            dims: measured.dims,
            clock: measured.clock.get(),
            weights: profile.recall.weights,
            summary: Summary::of(
                &measured
                    .queries
                    .iter()
                    .map(|(id, result)| (id.clone(), result.scores))
                    .collect(),
            ),
            queries: measured.queries,
        },
        latency: LatencyReport {
            elapsed: started.elapsed(),
            budget: profile.time_budget,
            fused: measured.fused,
            channels: measured.channels,
        },
    })
}

pub(crate) struct Node {
    pub(crate) store: Store,
    pub(crate) dir: tempfile::TempDir,
}

impl Node {
    /// A migrated node. The ports are picked free and may be taken before the
    /// node binds them, so that failure alone is retried.
    pub(crate) async fn open() -> Result<Self, Error> {
        let mut attempts = 0;
        loop {
            let dir = private_dir()?;
            match Store::open(&config(&dir.path().join("hiqlite"))?).await {
                Ok(store) => {
                    // The sets the cell declares (spec 010 B-3): the
                    // workers' queue is the chassis's.
                    let migrated = store
                        .handle()
                        .migrate_sets(
                            aicortex_store::migrations(),
                            &[rahi_store::coordination_set(), rahi_store::receipt_set()],
                        )
                        .await;
                    if let Err(error) = migrated {
                        store.shutdown().await?;
                        return Err(error);
                    }
                    return Ok(Self { store, dir });
                }
                Err(error)
                    if attempts < 4 && error.message().contains("Address already in use") =>
                {
                    attempts += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// A temporary directory that only this user can enter, whatever the umask. It
/// goes when it is dropped, so on an error and on a panic too.
pub(crate) fn private_dir() -> Result<tempfile::TempDir, Error> {
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|error| Error::Io(format!("no temporary directory: {error}")))
}

fn config(data_dir: &Path) -> Result<StoreConfig, Error> {
    let (raft_addr, api_addr) = free_addrs()?;
    Ok(StoreConfig {
        node_id: 1,
        nodes: Vec::new(),
        data_dir: data_dir.to_path_buf(),
        raft_addr,
        api_addr,
        // Fixed, and protecting nothing: the node holds the committed corpus,
        // lives for one run, and is reachable from this machine only.
        secrets: StoreSecrets {
            secret_raft: "raft-secret-of-a-temporary-node".to_owned(),
            secret_api: "api-secret-of-a-temporary-node".to_owned(),
            enc_keys: EncKeys {
                active: ACTOR.to_owned(),
                keys: vec![EncKey {
                    id: ACTOR.to_owned(),
                    key: vec![7_u8; 32],
                }],
            },
        },
        backup_keep_days: 1,
        s3: None,
    })
}

/// Two loopback ports, held together so that they differ.
fn free_addrs() -> Result<(SocketAddr, SocketAddr), Error> {
    let io = |error: std::io::Error| Error::Io(format!("no loopback port: {error}"));
    let first = TcpListener::bind("127.0.0.1:0").map_err(io)?;
    let second = TcpListener::bind("127.0.0.1:0").map_err(io)?;
    Ok((
        first.local_addr().map_err(io)?,
        second.local_addr().map_err(io)?,
    ))
}

/// One provider shared by the worker and by every recall.
pub(crate) struct Shared<P>(Arc<P>);

impl<P> Shared<P> {
    pub(crate) fn new(provider: P) -> Self {
        Self(Arc::new(provider))
    }
}

impl<P> Clone for Shared<P> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<P: EmbeddingProvider> EmbeddingProvider for Shared<P> {
    fn id(&self) -> ModelId {
        self.0.id()
    }

    fn dims(&self) -> u16 {
        self.0.dims()
    }

    fn normalized(&self) -> bool {
        self.0.normalized()
    }

    async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
        self.0.embed(batch).await
    }

    fn billing(&self) -> Billing {
        self.0.billing()
    }

    async fn embed_billed(&self, batch: &[&str]) -> Result<Embedded, Error> {
        self.0.embed_billed(batch).await
    }
}

struct Measured {
    model: String,
    dims: u16,
    clock: UnixSeconds,
    queries: BTreeMap<String, QueryResult>,
    fused: Latency,
    channels: BTreeMap<&'static str, Latency>,
}

/// Import `corpus`, embed it and extract its entities. Returns the scope that
/// holds it, the active model, and what the clock reads.
pub(crate) async fn load<P: EmbeddingProvider>(
    store: &StoreHandle,
    corpus: &Corpus,
    provider: Shared<P>,
) -> Result<(Scope, ModelRevision, UnixSeconds), Error> {
    let newest = corpus
        .memories()
        .values()
        .map(|memory| memory.created)
        .max();
    let clock = UnixSeconds::new(
        newest
            .map_or(0, AicortexTime::get)
            .saturating_add(CLOCK_AFTER_NEWEST_SECS),
    );
    let scope = Scope::personal(Sub::new(ACTOR));
    // Active before the first capture, or capture stages no embedding work.
    let model = activate_provider(store, &provider, clock).await?.model;
    import(store, &scope, corpus).await?;
    let scope_id = ScopeId::of(&scope);
    drain_embeddings(store, &scope_id, provider, clock).await?;
    extract(store, &scope_id, clock).await?;
    Ok((scope, model, clock))
}

async fn measure<P: EmbeddingProvider>(
    store: &StoreHandle,
    corpus: &Corpus,
    profile: &Profile,
    provider: Shared<P>,
) -> Result<Measured, Error> {
    let (scope, model, clock) = load(store, corpus, provider.clone()).await?;
    let model_id = model.model_id.as_str().to_owned();
    let dims = model.dims;
    let recall = Recall::new(store.clone(), provider, FixedClock(clock), profile.recall);
    let delivery = Delivery::new(store.clone(), DeliveryConfig::default());
    let mut queries = BTreeMap::new();
    let mut fused = Vec::new();
    let mut channels: BTreeMap<&'static str, Vec<Duration>> = BTreeMap::new();
    for (id, query) in corpus.queries() {
        let mut request = Query::new(scope.clone(), query.text.clone(), profile.k);
        request.budget = profile.channel_budget;
        let started = Instant::now();
        let result = ask(&recall, &request, id).await?;
        fused.push(started.elapsed());
        let evidence = deliver(&delivery, &scope, &result, &query.judgment.grades).await?;
        let returned: Vec<_> = result.memories.iter().map(|m| m.memory_id).collect();
        queries.insert(
            id.clone(),
            QueryResult {
                category: query.category,
                scores: QueryScores::of(&returned, &query.judgment.grades, result.truncated()),
                returned,
                evidence,
            },
        );
        for channel in Channel::ALL {
            request.channels = ChannelSet::of([channel]);
            let started = Instant::now();
            recall.recall(&request).await?;
            channels
                .entry(channel.label())
                .or_default()
                .push(started.elapsed());
        }
    }
    let empty = || Error::Validation("a corpus without queries measures nothing".to_owned());
    Ok(Measured {
        model: model_id,
        dims,
        clock,
        queries,
        fused: Latency::of(&fused).ok_or_else(empty)?,
        channels: channels
            .into_iter()
            .map(|(channel, samples)| Ok((channel, Latency::of(&samples).ok_or_else(empty)?)))
            .collect::<Result<_, Error>>()?,
    })
}

/// Recall `request`. A channel that did not run is an error, because the result
/// would measure less than recall does.
pub(crate) async fn ask<P: EmbeddingProvider>(
    recall: &Recall<Shared<P>, FixedClock>,
    request: &Query,
    id: &str,
) -> Result<RecallResult, Error> {
    let result = recall.recall(request).await?;
    let skipped = result.trace.per_channel.iter().find_map(|trace| {
        let reason = trace.skipped.as_deref()?;
        Some((trace.channel.label(), reason))
    });
    if let Some((channel, reason)) = skipped {
        return Err(Error::Integrity(format!(
            "query {id}: the {channel} channel did not run: {reason}"
        )));
    }
    Ok(result)
}

/// Deliver one result in every unit, and count what each costs and holds.
async fn deliver(
    delivery: &Delivery,
    scope: &Scope,
    result: &RecallResult,
    grades: &Grades,
) -> Result<BTreeMap<&'static str, Evidence>, Error> {
    let failed = |error: DeliveryError| match error {
        DeliveryError::Store(error) => error,
        other => Error::Integrity(format!("evidence was not delivered: {other}")),
    };
    let mut units = BTreeMap::new();
    for unit in UNITS {
        let request = DeliveryRequest::parse(Some(unit), None, None).map_err(failed)?;
        let delivered = delivery
            .deliver(scope, result, &request)
            .await
            .map_err(failed)?
            .ok_or_else(|| Error::Integrity(format!("no {unit} evidence was delivered")))?;
        units.insert(unit, Evidence::of(&delivered.report, grades));
    }
    Ok(units)
}

/// Capture every memory, oldest first, so that what a memory supersedes is
/// already committed.
async fn import(store: &StoreHandle, scope: &Scope, corpus: &Corpus) -> Result<(), Error> {
    let gate = Gate::standard();
    let lifecycle = Lifecycle::new();
    let mut memories: Vec<&CorpusMemory> = corpus.memories().values().collect();
    memories.sort_by_key(|memory| (memory.created, memory.id));
    for memory in memories {
        let id = memory.id;
        match capture(store, &gate, &lifecycle, scope, memory).await? {
            Stored::New => {}
            Stored::Merged(other) => {
                return Err(Error::Validation(format!(
                    "capture merged memory {id} into {other}: the two have the same content"
                )));
            }
            Stored::NotAdmitted(reason) => {
                return Err(Error::Validation(format!(
                    "the gate does not admit memory {id}: {reason}"
                )));
            }
        }
    }
    Ok(())
}

/// What the capture path made of one memory.
pub(crate) enum Stored {
    /// It is there under its own id.
    New,
    /// Its content already was, under this id.
    Merged(MemoryId),
    /// The gate refused it, for the reason with this code.
    NotAdmitted(&'static str),
}

/// Take one memory through the gate and the capture transaction.
pub(crate) async fn capture(
    store: &StoreHandle,
    gate: &Gate,
    lifecycle: &Lifecycle,
    scope: &Scope,
    memory: &CorpusMemory,
) -> Result<Stored, Error> {
    let id = memory.id;
    let candidate = Candidate::new(parts(scope, memory)?, Origin::Authenticated);
    let verdict = gate.evaluate(&candidate);
    let admitted = match (verdict.admitted(), verdict.reason()) {
        (Some(admitted), None) => admitted,
        (_, reason) => {
            let code = reason.map_or("no reason", |reason| reason.code());
            return Ok(Stored::NotAdmitted(code));
        }
    };
    let work = Envelope::new(
        "memory",
        Some(scope.owner.as_str().to_owned()),
        id.to_string(),
        Revision::new(1),
    );
    let mut txn = TxnBuilder::new();
    let captured = lifecycle.capture(store, &mut txn, admitted, &work).await?;
    if captured != Captured::Inserted(id) {
        return Ok(Stored::Merged(captured.id()));
    }
    if let Some(old) = memory.supersedes {
        lifecycle
            .supersede(store, &mut txn, scope, old, id, memory.created)
            .await?;
    }
    store.txn(txn.into_statements()).await?;
    Ok(Stored::New)
}

fn parts(scope: &Scope, memory: &CorpusMemory) -> Result<MemoryParts, Error> {
    let invalid = |error: aicortex_types::TypeError| Error::Validation(error.to_string());
    let mut body = MemoryBody::text(memory.text.clone());
    if let Some(title) = &memory.title {
        body = body.with_title(title.clone());
    }
    let mut provenance = Provenance::captured(
        SourceRef::new(SourceSystem::new(ACTOR).map_err(invalid)?),
        memory.created,
        memory.created,
    );
    provenance.derived_from = memory.supersedes.into_iter().collect();
    provenance.conversation.clone_from(&memory.conversation);
    Ok(MemoryParts {
        id: memory.id,
        scope: scope.clone(),
        kind: memory.kind,
        body,
        actor: Actor::human(ActorId::new(ACTOR).map_err(invalid)?),
        provenance,
        trust: TrustClass::Assertion,
        importance: Importance::at(memory.created).map_err(invalid)?,
        created: memory.created,
    })
}

/// Drain until nothing is claimable. The clock does not move, so a retry
/// would never come due: the first failure ends the run.
pub(crate) async fn drain_embeddings<P: EmbeddingProvider>(
    store: &StoreHandle,
    scope: &ScopeId,
    provider: Shared<P>,
    clock: UnixSeconds,
) -> Result<(), Error> {
    let model = ModelRegistry::active(store)
        .await?
        .ok_or_else(|| Error::Integrity("no embedding model is active".to_owned()))?;
    let revision = model.revision;
    let worker = EmbeddingWorker::new(
        provider,
        model,
        default_chunker()?,
        default_worker_config(),
        ACTOR,
    )?;
    loop {
        let report = worker.drain(store, clock).await?;
        if report.failed + report.dead + report.quarantined > 0 {
            return Err(Error::Integrity(format!(
                "embedding did not finish: {report:?}"
            )));
        }
        if report.claimed == 0 {
            break;
        }
    }
    let coverage = ModelRegistry::coverage(store, scope.as_str()).await?;
    match coverage.iter().find(|c| c.revision == revision) {
        Some(c) if c.embedded == c.total => Ok(()),
        other => Err(Error::Integrity(format!(
            "embedding left memories without vectors: {other:?}"
        ))),
    }
}

/// Run 017's pattern extractor over the scope, so the graph channel has what
/// it would have in service.
pub(crate) async fn extract(
    store: &StoreHandle,
    scope: &ScopeId,
    clock: UnixSeconds,
) -> Result<(), Error> {
    let mut cursor = None;
    loop {
        let batch = schedule(
            store,
            scope.as_str(),
            &PatternExtractor,
            cursor,
            aicortex_graph::worker::MAX_SCHEDULE_BATCH,
            clock,
        )
        .await?;
        cursor = batch.cursor;
        if !batch.more {
            break;
        }
    }
    let worker = ExtractionWorker::new(PatternExtractor, ExtractionConfig::standard(), ACTOR)?;
    loop {
        let report = worker.drain(store, clock).await?;
        if report.failed + report.dead + report.quarantined > 0 {
            return Err(Error::Integrity(format!(
                "extraction did not finish: {report:?}"
            )));
        }
        if report.claimed == 0 {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_temporary_directory_is_the_users_alone_and_goes_with_an_error() {
        let dir = private_dir().unwrap();
        let path = dir.path().to_path_buf();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        std::fs::write(path.join("file"), "text").unwrap();
        let fails = move || -> Result<(), Error> {
            let _held = dir;
            Err(Error::Io("stopped".to_owned()))
        };
        assert!(fails().is_err());
        assert!(!path.exists());
    }
}

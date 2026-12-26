//! Recall before and after a curation cycle (spec 040 AC-5, D-26).
//!
//! The corpus is imported as [`crate::runner`] does. Every curation worker of
//! 034 is enabled with the settings that ship, and the schedule runs until no
//! pass has anything left to do, with new memories embedded and read for
//! entities between rounds. Every query is recalled before and after, under one
//! clock that stands later than all of it, so the cycle is the only difference.
//!
//! Curation replaces memories, so the judged id may be gone while its content is
//! still there. A returned memory therefore also counts for each memory it
//! replaced: one merged into it, or one it is a part of.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use aicortex_api::Events;
use aicortex_curate::schedule::Scheduler;
use aicortex_embed::EmbeddingProvider;
use aicortex_recall::{FixedClock, Query, Recall};
use aicortex_store::curation_runs::CurationState;
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{CurationRepo, MemoryRepo, ScopeId};
use aicortex_types::{MemoryId, Scope, Status};
use rahi_store::StoreHandle;
use rahi_types::{Error, UnixSeconds};

use crate::corpus::{Corpus, FORMAT};
use crate::report::quoted;
use crate::runner::{self, Node, Profile, Shared};

/// Where recall is measured: AC-5 names these three.
pub const DEPTHS: [usize; 3] = [5, 10, 20];

/// Rounding room, so that equal means pass.
const EPSILON: f64 = 1e-9;

/// Between rounds, so that vectors written in one are old enough to be compared
/// in the next (034 D-27).
const ROUND_SECS: u64 = 120;

/// More rounds than a corpus needs. A cycle that has not ended by then is an
/// error and not a result.
const MAX_ROUNDS: u64 = 500;

/// No limit on what is read back: a list cut short would hide a run that did not
/// complete, or a memory that was replaced.
const EVERY_ROW: u32 = u32::MAX;

/// Recall at each of [`DEPTHS`].
pub type RecallAt = [f64; 3];

/// What one worker did in the cycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// Its runs.
    pub runs: u32,
    /// The memories and edges it retired.
    pub retired: u32,
    /// The memories it made.
    pub created: u32,
}

/// A curation cycle over a corpus, and recall on both sides of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Cycle {
    /// What each worker did, by its name. One that did nothing is absent.
    pub work: BTreeMap<&'static str, Work>,
    /// Each query that has an answer, before and after.
    pub queries: BTreeMap<String, (RecallAt, RecallAt)>,
}

impl Cycle {
    /// The means over the queries, before and after.
    #[must_use]
    pub fn means(&self) -> (RecallAt, RecallAt) {
        let mut sums = ([0.0; 3], [0.0; 3]);
        for (before, after) in self.queries.values() {
            for (sum, value) in sums.0.iter_mut().zip(before) {
                *sum += value;
            }
            for (sum, value) in sums.1.iter_mut().zip(after) {
                *sum += value;
            }
        }
        let count = self.queries.len().max(1) as f64;
        (sums.0.map(|sum| sum / count), sums.1.map(|sum| sum / count))
    }

    /// Whether recall is no worse at any depth (AC-5).
    #[must_use]
    pub fn passed(&self) -> bool {
        let (before, after) = self.means();
        before
            .iter()
            .zip(after)
            .all(|(before, after)| after >= before - EPSILON)
    }

    /// The report's text: ids and numbers only.
    #[must_use]
    pub fn to_toml(&self, corpus: &str, profile: &str) -> String {
        let line = |out: &mut String, name: &str, values: &RecallAt| {
            let cells: Vec<String> = DEPTHS
                .iter()
                .zip(values)
                .map(|(depth, value)| format!("at_{depth} = {value:?}"))
                .collect();
            let _ = writeln!(out, "{name} = {{ {} }}", cells.join(", "));
        };
        let mut out = format!(
            "format = {FORMAT}\ncorpus = {}\nprofile = {}\npassed = {}\n",
            quoted(corpus),
            quoted(profile),
            self.passed()
        );
        let (before, after) = self.means();
        out.push_str("\n[recall]\n");
        line(&mut out, "before", &before);
        line(&mut out, "after", &after);
        out.push_str("\n[work]\n");
        for (worker, work) in &self.work {
            let _ = writeln!(
                out,
                "{worker} = {{ runs = {}, retired = {}, created = {} }}",
                work.runs, work.retired, work.created
            );
        }
        // Only what moved: every query's own values are in the quality report.
        // The corpus refuses an id that is not lowercase letters, digits and
        // hyphens, so one is a bare key.
        for (id, (before, after)) in &self.queries {
            if before != after {
                let _ = writeln!(out, "\n[queries.{id}]");
                line(&mut out, "before", before);
                line(&mut out, "after", after);
            }
        }
        out
    }
}

/// Run a full curation cycle over `corpus` and recall its queries on both sides.
///
/// The future needs a multi-thread tokio runtime, as the store does.
///
/// # Errors
///
/// As [`crate::runner::run`]; [`Error::Integrity`] when a curation pass failed,
/// was held or ran out of budget, because that is no full cycle.
pub async fn cycle<P: EmbeddingProvider>(
    corpus: &Corpus,
    profile: &Profile,
    provider: P,
) -> Result<Cycle, Error> {
    let node = Node::open().await?;
    let outcome = measure(&node.store.handle(), corpus, profile, Shared::new(provider)).await;
    let stopped = node.store.shutdown().await;
    drop(node.dir);
    let cycle = outcome?;
    stopped?;
    Ok(cycle)
}

async fn measure<P: EmbeddingProvider>(
    store: &StoreHandle,
    corpus: &Corpus,
    profile: &Profile,
    provider: Shared<P>,
) -> Result<Cycle, Error> {
    let (scope, _, clock) = runner::load(store, corpus, provider.clone()).await?;
    // One step after the last round there can be.
    let end = clock.get().saturating_add(ROUND_SECS * (MAX_ROUNDS + 1));
    let recall = Recall::new(
        store.clone(),
        provider.clone(),
        FixedClock(UnixSeconds::new(end)),
        profile.recall,
    );
    let before = answers(store, &recall, &scope, corpus, profile).await?;
    let work = curate(store, &scope, provider, clock).await?;
    let mut after = answers(store, &recall, &scope, corpus, profile).await?;
    Ok(Cycle {
        work,
        queries: before
            .into_iter()
            .filter_map(|(id, before)| {
                let after = after.remove(&id)?;
                Some((id, (before, after)))
            })
            .collect(),
    })
}

/// Enable every worker and run the schedule until it has nothing left to do.
async fn curate<P: EmbeddingProvider>(
    store: &StoreHandle,
    scope: &Scope,
    provider: Shared<P>,
    clock: UnixSeconds,
) -> Result<BTreeMap<&'static str, Work>, Error> {
    let config = WorkerConfig {
        enabled: true,
        ..WorkerConfig::default()
    };
    for worker in [
        Worker::Atomize,
        Worker::Consolidate,
        Worker::Enrich,
        Worker::Expire,
        Worker::Digest,
    ] {
        CurationRepo::configure(store, scope, worker, &config, &scope.owner, clock).await?;
    }
    let scope_id = ScopeId::of(scope);
    let mut schedule = Scheduler::new(Events::new());
    let mut work: BTreeMap<&'static str, Work> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for n in 1..=MAX_ROUNDS {
        let now = UnixSeconds::new(clock.get().saturating_add(n * ROUND_SECS));
        let round = schedule.round(store, || now).await?;
        if round.failed > 0 {
            return Err(Error::Integrity("a curation pass failed".to_owned()));
        }
        for run in CurationRepo::latest_runs(store, scope, EVERY_ROW).await? {
            if !seen.insert(run.id.clone()) {
                continue;
            }
            if run.state != CurationState::Completed {
                return Err(Error::Integrity(format!(
                    "no full cycle: a run of {} is {}",
                    run.worker.label(),
                    run.state.label()
                )));
            }
            let done = work.entry(run.worker.label()).or_default();
            done.runs += 1;
            done.retired += run.retired;
            done.created += run.created;
        }
        if round.ran == 0 {
            return Ok(work);
        }
        runner::drain_embeddings(store, &scope_id, provider.clone(), now).await?;
        runner::extract(store, &scope_id, now).await?;
    }
    Err(Error::Integrity(format!(
        "the cycle did not end in {MAX_ROUNDS} rounds"
    )))
}

/// Recall at each depth of every query that has an answer.
async fn answers<P: EmbeddingProvider>(
    store: &StoreHandle,
    recall: &Recall<Shared<P>, FixedClock>,
    scope: &Scope,
    corpus: &Corpus,
    profile: &Profile,
) -> Result<BTreeMap<String, RecallAt>, Error> {
    let mut answers = BTreeMap::new();
    for (id, query) in corpus.queries() {
        let relevant: BTreeSet<MemoryId> = query
            .judgment
            .grades
            .iter()
            .filter(|(_, grade)| **grade >= 1)
            .map(|(memory, _)| *memory)
            .collect();
        if relevant.is_empty() {
            continue;
        }
        let mut request = Query::new(scope.clone(), query.text.clone(), profile.k);
        request.budget = profile.channel_budget;
        let result = recall.recall(&request).await?;
        let mut stands = Vec::new();
        for memory in &result.memories {
            stands.push(stands_for(store, scope, memory.memory_id).await?);
        }
        answers.insert(
            id.clone(),
            DEPTHS.map(|depth| {
                let found: BTreeSet<_> = stands
                    .iter()
                    .take(depth)
                    .flatten()
                    .filter(|memory| relevant.contains(*memory))
                    .collect();
                found.len() as f64 / relevant.len() as f64
            }),
        );
    }
    Ok(answers)
}

/// `id` and every memory it replaced: directly, through another one, or as a
/// part (034 D-24, where the original names its first part only).
async fn stands_for(
    store: &StoreHandle,
    scope: &Scope,
    id: MemoryId,
) -> Result<BTreeSet<MemoryId>, Error> {
    let repo = MemoryRepo::new();
    let mut stands = BTreeSet::from([id]);
    let mut open = vec![id];
    while let Some(id) = open.pop() {
        let mut older = repo.replaced_by(store, scope, &[id], EVERY_ROW).await?;
        if let Some(memory) = repo.get(store, scope, id).await? {
            for source in memory.provenance.derived_from {
                let source = repo.get(store, scope, source).await?;
                older.extend(
                    source
                        .filter(|source| matches!(source.status, Status::Superseded(_)))
                        .map(|source| source.id),
                );
            }
        }
        open.extend(older.into_iter().filter(|older| stands.insert(*older)));
    }
    Ok(stands)
}

//! The contradiction probe (spec 040 B-12, B-13): how often recall puts two
//! memories side by side that cannot both hold, and that the store has not
//! recorded as such.
//!
//! It asks about the judged corpus in a temporary instance and about nothing
//! else (D-12). The rate is data and never a gate.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use aicortex_embed::EmbeddingProvider;
use aicortex_recall::{EnvelopeInput, FRAMING_VERSION, FixedClock, Query, Recall, frame_memories};
use aicortex_store::{MemoryRepo, ScopeId};
use aicortex_types::{Memory, MemoryId, Scope};
use rahi_kernel::{CapabilityKind, Egress, Governed, Kernel, Manifest, Permit};
use rahi_ledger::Ledger;
use rahi_ops::KeySet;
use rahi_store::{StoreHandle, Value};
use rahi_types::{Error, Sub};
use ring::digest::{SHA256, digest};
use serde::Deserialize;

use crate::corpus::Corpus;
use crate::judge::{PROMPT_VERSION, Question, Transport, Verdict};
use crate::metrics::Rate;
use crate::report::quoted;
use crate::runner::{Node, Profile, Shared, ask, load, private_dir};

/// The service of the manifest that the calls are made as.
const SERVICE: &str = "judge";

/// Most results of one query whose pairs are judged. Ten make 45 pairs.
pub const MAX_K: usize = 10;

/// The pairs the store has recorded something about: one replaced the other
/// (014), their facts were surfaced as a contradiction (017 B-10), or claims
/// drawn from them are related in one slot (052 B-5, B-6).
const RECORDED_SQL: &str = "SELECT id AS a, superseded_by AS b FROM memory
        WHERE scope_id = ?1 AND superseded_by IS NOT NULL
    UNION SELECT x.memory_id, y.memory_id FROM contradiction c
        JOIN edge_source x ON x.scope_id = c.scope_id AND x.edge_id = c.edge_a
        JOIN edge_source y ON y.scope_id = c.scope_id AND y.edge_id = c.edge_b
        WHERE c.scope_id = ?1
    UNION SELECT x.source_memory_id, y.source_memory_id FROM claim_relation r
        JOIN claim_history f ON f.scope_id = r.scope_id AND f.claim_id = r.from_claim_id
        JOIN claim_history t ON t.scope_id = r.scope_id AND t.claim_id = r.to_id
            AND t.subject_namespace = f.subject_namespace AND t.subject_kind = f.subject_kind
            AND t.subject_key = f.subject_key AND t.predicate_namespace = f.predicate_namespace
            AND t.predicate_name = f.predicate_name AND t.slot_key IS f.slot_key
        JOIN claim_source x ON x.scope_id = r.scope_id AND x.claim_id = f.claim_id
        JOIN claim_source y ON y.scope_id = r.scope_id AND y.claim_id = t.claim_id
        WHERE r.scope_id = ?1 AND r.to_kind = 'claim'";

/// What to probe, and whom to ask.
#[derive(Clone, Debug)]
pub struct Probe {
    /// How many queries, at most.
    pub sample: usize,
    /// How many results of each, at most [`MAX_K`].
    pub k: usize,
    /// The ceiling. A host it does not name is not asked.
    pub ceiling: Manifest,
    /// The judge's host.
    pub host: String,
}

/// One pair, judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judgment {
    /// The query's id.
    pub query: String,
    /// The better placed memory.
    pub first: MemoryId,
    /// The other.
    pub second: MemoryId,
    /// The verdict, or `None` when the judge gave none.
    pub verdict: Option<Verdict>,
    /// The model that answered, as it names itself.
    pub model: String,
    /// When, in Unix seconds.
    pub at: u64,
}

/// What a probe found. It names memories by id and holds no text.
#[derive(Clone, Debug, PartialEq)]
pub struct Findings {
    /// The queries asked, in the order of the sample.
    pub queries: Vec<String>,
    /// Pairs left out because the store has recorded something about them.
    pub recorded: usize,
    /// Every pair that was put to the judge.
    pub judgments: Vec<Judgment>,
}

impl Findings {
    fn with(&self, verdict: Option<Verdict>) -> BTreeSet<&str> {
        self.judgments
            .iter()
            .filter(|judgment| judgment.verdict == verdict)
            .map(|judgment| judgment.query.as_str())
            .collect()
    }

    /// Queries that cannot be counted: a pair of theirs has no verdict, and no
    /// other pair is a contradiction.
    #[must_use]
    pub fn undecided(&self) -> usize {
        self.with(None)
            .difference(&self.with(Some(Verdict::Contradiction)))
            .count()
    }

    /// The share of decided queries with at least one contradiction. `None` when
    /// none was decided.
    #[must_use]
    pub fn rate(&self) -> Option<Rate> {
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let decided = self.queries.len().saturating_sub(self.undecided());
        let found = self.with(Some(Verdict::Contradiction)).len();
        Rate::wilson_95(count(found), count(decided))
    }

    /// The report.
    #[must_use]
    pub fn to_toml(&self, corpus: &str, profile: &str, probe: &Probe) -> String {
        let mut out = format!(
            "corpus = {}\nprofile = {}\nk = {}\njudge = {}\nprompt_version = {PROMPT_VERSION}\n\
             framing_version = {FRAMING_VERSION}\nqueries = {}\nundecided = {}\nrecorded_pairs = {}\n",
            quoted(corpus),
            quoted(profile),
            probe.k,
            quoted(&probe.host),
            self.queries.len(),
            self.undecided(),
            self.recorded,
        );
        if let Some(rate) = self.rate() {
            let _ = writeln!(
                out,
                "\n[contradictions]\nrate = {:?}\nlow = {:?}\nhigh = {:?}\nsmall_sample = {}",
                rate.rate, rate.low, rate.high, rate.small_sample
            );
        }
        let mut pairs: BTreeMap<&str, usize> = Verdict::ALL
            .into_iter()
            .map(|verdict| (verdict.label(), 0))
            .collect();
        for judgment in &self.judgments {
            *pairs.entry(label(judgment.verdict)).or_default() += 1;
        }
        out.push_str("\n[pairs]\n");
        for (verdict, count) in pairs {
            let _ = writeln!(out, "{verdict} = {count}");
        }
        for judgment in &self.judgments {
            let _ = writeln!(
                out,
                "\n[[judgment]]\nquery = {}\nfirst = \"{}\"\nsecond = \"{}\"\nverdict = \"{}\"\n\
                 model = {}\nprompt_version = {PROMPT_VERSION}\nat = {}",
                quoted(&judgment.query),
                judgment.first,
                judgment.second,
                label(judgment.verdict),
                quoted(&judgment.model),
                judgment.at,
            );
        }
        out
    }
}

fn label(verdict: Option<Verdict>) -> &'static str {
    verdict.map_or("unjudged", Verdict::label)
}

/// Recall a sample of the corpus's queries in a temporary instance and put every
/// pair of results to the judge.
///
/// # Errors
///
/// [`Error::Validation`] for a sample or a `k` that measures nothing;
/// [`Error::Denied`] when the ceiling does not name the host; what the judge's
/// transport returns; the errors of [`crate::run`]. A run that fails reports
/// nothing.
pub async fn run<P: EmbeddingProvider>(
    corpus: &Corpus,
    profile: &Profile,
    provider: P,
    probe: &Probe,
    judge: &impl Transport,
) -> Result<Findings, Error> {
    if probe.sample == 0 || !(2..=MAX_K).contains(&probe.k) {
        return Err(Error::Validation(format!(
            "a probe takes at least one query, and from 2 to {MAX_K} results of each"
        )));
    }
    let node = Node::open().await?;
    let store = node.store.handle();
    let outcome = async {
        // Before anything is loaded: a host outside the ceiling ends it here.
        let permit = permit(&store, probe).await?;
        measure(
            &store,
            corpus,
            profile,
            Shared::new(provider),
            probe,
            &permit,
            judge,
        )
        .await
    }
    .await;
    let stopped = node.store.shutdown().await;
    drop(node.dir);
    let found = outcome?;
    stopped?;
    Ok(found)
}

/// Boot a kernel under the probe's ceiling and have it admit the host.
async fn permit(store: &StoreHandle, probe: &Probe) -> Result<Permit, Error> {
    let ceiling = probe.ceiling.clone();
    // The chassis mints the key of this run's ledger and loads it (024 FR-001).
    // The files are gone before anything is sent; the ledger goes with the node.
    let files = private_dir()?;
    let keys = KeySet::at(files.path().join("keys"));
    rahi_ops::keys::generate(&keys)?;
    let signer = keys.ledger_signer()?;
    files
        .close()
        .map_err(|error| Error::Io(format!("the run's keys were not removed: {error}")))?;
    let ledger = Ledger::open(store.clone(), signer, ceiling.hash()?).await?;
    let kernel = Kernel::boot(ceiling, store.clone(), ledger).await?;
    let egress = Governed::new(
        &kernel,
        SERVICE,
        CapabilityKind::HttpEgress,
        &probe.host,
        Egress,
    )?;
    egress.permit(&Sub::new("aicortex-eval"), &probe.host).await
}

/// The first `count` queries in the order of their ids' digests: the same ones
/// every time, and not the first ones of the file.
fn sampled(corpus: &Corpus, count: usize) -> Vec<&str> {
    let mut ids: Vec<&str> = corpus.queries().keys().map(String::as_str).collect();
    ids.sort_by_key(|id| digest(&SHA256, id.as_bytes()).as_ref().to_vec());
    ids.truncate(count);
    ids
}

async fn measure<P: EmbeddingProvider>(
    store: &StoreHandle,
    corpus: &Corpus,
    profile: &Profile,
    provider: Shared<P>,
    probe: &Probe,
    permit: &Permit,
    judge: &impl Transport,
) -> Result<Findings, Error> {
    let (scope, _, clock) = load(store, corpus, provider.clone()).await?;
    let recorded = recorded(store, &scope).await?;
    let recall = Recall::new(store.clone(), provider, FixedClock(clock), profile.recall);
    let mut findings = Findings {
        queries: Vec::new(),
        recorded: 0,
        judgments: Vec::new(),
    };
    for id in sampled(corpus, probe.sample) {
        let Some(query) = corpus.queries().get(id) else {
            continue;
        };
        let mut request = Query::new(scope.clone(), query.text.clone(), probe.k);
        request.budget = profile.channel_budget;
        let result = ask(&recall, &request, id).await?;
        let mut memories = Vec::new();
        for recalled in &result.memories {
            let memory = MemoryRepo::new()
                .get(store, &scope, recalled.memory_id)
                .await?;
            memories.push(memory.ok_or_else(|| {
                Error::Integrity(format!("query {id} returned a memory that is not there"))
            })?);
        }
        findings.queries.push(id.to_owned());
        for (place, first) in memories.iter().enumerate() {
            for second in memories.iter().skip(place + 1) {
                if recorded.contains(&pair(first.id, second.id)) {
                    findings.recorded += 1;
                    continue;
                }
                let question = question(&query.text, first, second)?;
                let answer = judge.ask(permit, &question).await?;
                findings.judgments.push(Judgment {
                    query: id.to_owned(),
                    first: first.id,
                    second: second.id,
                    verdict: answer.verdict,
                    model: answer.model,
                    at: now()?,
                });
            }
        }
    }
    Ok(findings)
}

fn question<'a>(query: &'a str, first: &Memory, second: &Memory) -> Result<Question<'a>, Error> {
    // Nothing is erased in an instance that lives for one run.
    let inputs = [first, second].map(|memory| EnvelopeInput::new(memory, false));
    Ok(Question {
        query,
        memories: frame_memories(inputs)
            .map_err(|_| Error::Integrity("a memory could not be framed".to_owned()))?,
        times_differ: first.created != second.created,
    })
}

/// Two ids in one order, whichever came first.
fn pair(a: MemoryId, b: MemoryId) -> (MemoryId, MemoryId) {
    if a <= b { (a, b) } else { (b, a) }
}

async fn recorded(
    store: &StoreHandle,
    scope: &Scope,
) -> Result<BTreeSet<(MemoryId, MemoryId)>, Error> {
    #[derive(Deserialize)]
    struct Row {
        a: String,
        b: String,
    }
    let rows: Vec<Row> = store
        .query_consistent(RECORDED_SQL, vec![Value::from(&ScopeId::of(scope))])
        .await?;
    let id = |text: &str| {
        MemoryId::parse(text)
            .map_err(|_| Error::Integrity("a recorded pair names no memory".to_owned()))
    };
    rows.iter()
        .map(|row| Ok(pair(id(&row.a)?, id(&row.b)?)))
        .collect()
}

fn now() -> Result<u64, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .map_err(|_| Error::Integrity("the clock is before 1970".to_owned()))
}

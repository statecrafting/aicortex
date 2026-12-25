//! The consolidator (spec 034 B-3, D-26 to D-28): memories that say the same
//! are merged into the earliest one, and pairs that only look alike go to a
//! person.
//!
//! Nothing is lost by a merge: the later memory stays, superseded, with its
//! own provenance.

use std::collections::{BTreeMap, BTreeSet};

use aicortex_index::{
    Comparable, Filter, PageSource, Restriction, ScanQuery, StoreRows, decode, decode_into, dot,
    normalize,
};
use aicortex_store::curation_runs::{
    ActionKind, CurationRun, CurationState, Retirement, RunAction, RunPlan, SubjectKind,
};
use aicortex_store::curation_tables::{Position, Worker};
use aicortex_store::{
    CurationRepo, DecisionOutbox, DecisionRefRepo, EmbeddingTarget, RefKind, ScopeId,
};
use aicortex_types::{Memory, MemoryId, MemoryKind, Scope, Status, TrustClass};
use rahi_ledger::Decision;
use rahi_store::{Blob, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;
use uuid::Uuid;

use crate::digest::is_digest;
use crate::review::{ReviewKind, pair_subject, sql_seconds, stage_supersede};
use crate::undo::undone;
use crate::worker::{
    Next, Pass, Planned, SETTLED, admit, commit, decision, end_abandoned, finish, lease_key,
    next_plan, still_settled,
};

/// The most memories one run compares with the rest of the scope.
pub const CONSOLIDATE_BATCH: u32 = 50;

/// The most memories one run merges away.
pub const MERGE_BATCH: u32 = 25;

/// The most similar memories looked at for one memory.
const NEAREST: usize = 20;

/// Rows of vectors read at a time.
const PAGE: u32 = 500;

/// A vector is compared only when it is this old, so that one written in the
/// same second cannot be passed over.
const SETTLED_SECS: i64 = 60;

/// Words that may differ between two memories that say the same.
const FILLERS: [&str; 3] = ["a", "an", "the"];

/// Words that turn a statement around: one of them is never a small difference.
const NEGATIONS: [&str; 6] = ["no", "not", "never", "none", "without", "cannot"];

/// The next memories after a position, in the order their vectors were
/// written, with a whole memory in one vector (D-27).
const NEXT_SQL: &str = "SELECT e.memory_id AS id, e.updated AS at, e.dims AS dims,
        e.normalized AS normalized, e.vector AS vector
    FROM embedding e JOIN memory m ON m.scope_id = e.scope_id AND m.id = e.memory_id
    WHERE e.scope_id = ?1 AND e.model_revision = ?2 AND e.model_id = ?3
      AND e.chunk_ordinal = 0 AND m.status = 'active'
      AND (e.updated > ?4 OR (e.updated = ?4 AND e.memory_id > ?5)) AND e.updated <= ?6
    ORDER BY e.updated, e.memory_id LIMIT ?7";

#[derive(Deserialize)]
struct NextRow {
    id: String,
    at: i64,
    dims: i64,
    normalized: i64,
    vector: Blob,
}

#[derive(Deserialize)]
struct ReadRow {
    record: String,
    valid_until: Option<i64>,
    settled: i64,
}

#[derive(Deserialize)]
struct SubjectRow {
    subject: String,
}

/// How alike two memories must be, in thousandths.
struct Bounds {
    similar: f32,
    confirm: usize,
}

impl Bounds {
    fn of(thresholds: &BTreeMap<String, i64>) -> Self {
        let read = |name: &str, default: u16| {
            let value = thresholds.get(name).copied();
            let value = value.and_then(|value| u16::try_from(value).ok());
            value
                .filter(|value| (1..=1000).contains(value))
                .unwrap_or(default)
        };
        let similar = read("consolidate_similar_permille", 950);
        Self {
            // Read as a decimal: the workspace allows no float arithmetic here
            // (010 B-1). It always reads; 1 would only merge equal vectors.
            similar: format!("{}.{:03}", similar / 1000, similar % 1000)
                .parse()
                .unwrap_or(1.0),
            confirm: usize::from(read("consolidate_confirm_permille", 1000)),
        }
    }
}

/// One memory, as it was read.
#[derive(Clone)]
struct Read {
    memory: Memory,
    record: String,
    valid_until: Option<i64>,
    /// Whether no person has yet to decide something about it, and none undid
    /// what a curator did to it.
    settled: bool,
}

/// A memory and the earlier one that says the same.
struct Merge {
    later: Read,
    earlier: MemoryId,
}

struct Comparison {
    plan: RunPlan,
    merges: Vec<Merge>,
    /// Pairs for a person, earlier first.
    pairs: BTreeSet<(MemoryId, MemoryId)>,
    /// The last memory compared; absent when there was none.
    position: Option<Position>,
    compared: u32,
    /// Whether more memories wait to be compared.
    more: bool,
}

impl Planned for Comparison {
    fn plan(&self) -> &RunPlan {
        &self.plan
    }

    fn is_idle(&self) -> bool {
        self.position.is_none()
    }
}

/// Compare one bounded batch of the scope's memories with the rest of it at
/// `now`: merge what says the same, and ask about what is only alike.
///
/// # Errors
///
/// [`Error::Conflict`] when another pass took the lease over; the store's
/// error otherwise.
pub async fn consolidate(
    store: &StoreHandle,
    scope: &Scope,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    let config = CurationRepo::config(store, scope, Worker::Consolidate).await?;
    if !config.enabled {
        return Ok(Pass::Off);
    }
    let lease = store
        .lease(&lease_key(&ScopeId::of(scope), Worker::Consolidate))
        .await?;
    let result = under_lease(store, scope, &Bounds::of(&config.thresholds), now).await;
    lease.release().await;
    result
}

async fn under_lease(
    store: &StoreHandle,
    scope: &Scope,
    bounds: &Bounds,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    let worker = Worker::Consolidate;
    end_abandoned(store, scope, worker, now).await?;
    let next = next_plan(store, scope, worker, MERGE_BATCH, now, |limit| {
        compare(store, scope, bounds, limit, now)
    })
    .await?;
    let found = match next {
        Next::Plan(found, _) => found,
        Next::End(pass) => return Ok(pass),
    };
    let run = match admit(store, scope, &found.plan, found.compared, now).await? {
        Ok(run) => run,
        Err(pass) => return Ok(pass),
    };
    let Some(by) = CurationRepo::configured_by(store, scope, worker).await? else {
        return finish(store, scope, &run, CurationState::Failed, false, now).await;
    };
    let decision = decision(scope, &run, &by);
    for merge in found.merges {
        merge_one(store, scope, &run, &decision, merge, now).await?;
    }
    let mut txn = TxnBuilder::new();
    for (earlier, later) in &found.pairs {
        txn.push(ask(scope, *earlier, *later, now)?);
    }
    if let Some(position) = &found.position {
        CurationRepo::stage_position(&mut txn, scope, &run.id, position)?;
    }
    store.txn(txn.into_statements()).await?;
    finish(
        store,
        scope,
        &run,
        CurationState::Completed,
        found.more,
        now,
    )
    .await
}

/// Compare the next memories with every vector of the scope, until `limit` of
/// them are to be merged away.
async fn compare(
    store: &StoreHandle,
    scope: &Scope,
    bounds: &Bounds,
    limit: u32,
    now: UnixSeconds,
) -> Result<Comparison, Error> {
    let mut found = Comparison {
        plan: RunPlan {
            worker: Worker::Consolidate,
            retirements: BTreeSet::new(),
            creations: 0,
            partial: false,
            unproven_empty: false,
        },
        merges: Vec::new(),
        pairs: BTreeSet::new(),
        position: None,
        compared: 0,
        more: false,
    };
    let target = EmbeddingTarget::observe(store).await?;
    let Some(model) = target.model() else {
        return Ok(found);
    };
    let scope_id = ScopeId::of(scope);
    let from = CurationRepo::position(store, scope, Worker::Consolidate).await?;
    let next: Vec<NextRow> = store
        .query_consistent(
            NEXT_SQL,
            vec![
                Value::from(&scope_id),
                Value::from(model.revision),
                Value::from(model.model_id.as_str()),
                Value::Integer(from.at),
                Value::from(from.id),
                Value::Integer(sql_seconds(now)?.saturating_sub(SETTLED_SECS)),
                Value::from(CONSOLIDATE_BATCH),
            ],
        )
        .await?;
    let Some(first) = next.first() else {
        return Ok(found);
    };
    found.more = next.len() == usize::try_from(CONSOLIDATE_BATCH).unwrap_or(usize::MAX);
    let comparable = Comparable {
        model_id: &model.model_id,
        revision: model.revision,
        dims: u16::try_from(first.dims)
            .map_err(|_| Error::Integrity("a vector's width is out of range".to_owned()))?,
        normalized: first.normalized != 0,
    };
    let near = nearest(store, &scope_id, comparable, &next, bounds.similar).await?;

    let mut read = BTreeMap::new();
    let mut gone: BTreeSet<MemoryId> = BTreeSet::new();
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    for (row, near) in next.iter().zip(near) {
        if found.merges.len() >= limit {
            found.more = true;
            break;
        }
        found.position = Some(Position {
            at: row.at,
            id: row.id.clone(),
        });
        found.compared = found.compared.saturating_add(1);
        let Some(near) = near else { continue };
        let Some(this) = load(store, scope, &mut read, &row.id, now).await? else {
            continue;
        };
        let mut alike = Vec::new();
        for id in near {
            if let Some(other) = load(store, scope, &mut read, &id, now).await?
                && other.memory.kind == this.memory.kind
            {
                alike.push(other);
            }
        }
        // The earliest first, so a group is merged into one memory.
        alike.sort_by_key(|other| age(&other.memory));
        let beside = alike
            .iter()
            .map(|other| in_order(&this.memory, &other.memory));
        let apart = kept_apart(store, &scope_id, beside.collect()).await?;
        for other in alike {
            if gone.contains(&this.memory.id) {
                break;
            }
            if gone.contains(&other.memory.id) {
                continue;
            }
            let (earlier, later) = if age(&other.memory) < age(&this.memory) {
                (other, this.clone())
            } else {
                (this.clone(), other)
            };
            if apart.contains(&pair_subject(earlier.memory.id, later.memory.id)) {
                continue;
            }
            if !says_the_same(&earlier, &later, bounds.confirm) {
                found.pairs.insert((earlier.memory.id, later.memory.id));
            } else {
                gone.insert(later.memory.id);
                found.merges.push(Merge {
                    later,
                    earlier: earlier.memory.id,
                });
            }
        }
    }
    // A memory that something was merged into may itself be merged further on.
    let into: BTreeMap<MemoryId, MemoryId> = found
        .merges
        .iter()
        .map(|merge| (merge.later.memory.id, merge.earlier))
        .collect();
    for merge in &mut found.merges {
        while let Some(earlier) = into.get(&merge.earlier) {
            merge.earlier = *earlier;
        }
    }
    // Following it can end at one that a person kept apart from the first.
    let ends = found
        .merges
        .iter()
        .map(|merge| pair_subject(merge.earlier, merge.later.memory.id));
    let apart = kept_apart(store, &scope_id, ends.collect()).await?;
    found
        .merges
        .retain(|merge| !apart.contains(&pair_subject(merge.earlier, merge.later.memory.id)));
    found
        .pairs
        .retain(|(earlier, later)| !gone.contains(earlier) && !gone.contains(later));
    forget_answered(store, &scope_id, &mut found.pairs).await?;
    found.plan.retirements = found
        .merges
        .iter()
        .map(|merge| Retirement {
            action: ActionKind::Supersede,
            subject_kind: SubjectKind::Memory,
            subject: merge.later.memory.id.to_string(),
            successor: Some(merge.earlier.to_string()),
        })
        .collect();
    Ok(found)
}

fn age(memory: &Memory) -> (UnixSeconds, MemoryId) {
    (memory.created, memory.id)
}

/// For each of `next`, the memories at least `similar` to it, nearest first,
/// read in one pass over the scope's vectors. `None` for a memory of several
/// vectors: none of them says what the whole does (D-27).
async fn nearest(
    store: &StoreHandle,
    scope_id: &ScopeId,
    model: Comparable<'_>,
    next: &[NextRow],
    similar: f32,
) -> Result<Vec<Option<Vec<String>>>, Error> {
    let mut wanted = Vec::with_capacity(next.len());
    for row in next {
        let mut vector = decode(row.vector.as_ref(), model.dims)?;
        // One without a direction is like nothing.
        wanted.push(normalize(&mut vector).is_ok().then_some(vector));
    }
    let filter = Filter::statuses([Status::Active])?.restricted(Restriction::default());
    let mut rows = StoreRows::new(
        store,
        &ScanQuery {
            scope: scope_id,
            model,
            vector: &[],
            k: NEAREST,
            filter: &filter,
        },
    );
    let mut near: Vec<Vec<(f32, String)>> = vec![Vec::new(); next.len()];
    let mut several = BTreeSet::new();
    let mut after: Option<(String, i64)> = None;
    let mut vector = Vec::new();
    loop {
        let after_ref = after.as_ref().map(|(id, ordinal)| (id.as_str(), *ordinal));
        let page = rows.page(after_ref, PAGE).await?;
        let Some(last) = page.last() else { break };
        after = Some((last.memory_id.clone(), last.chunk_ordinal));
        for row in page {
            if row.chunk_ordinal > 0 {
                several.insert(row.memory_id);
                continue;
            }
            decode_into(row.vector.as_ref(), model.dims, &mut vector)?;
            if !model.normalized && normalize(&mut vector).is_err() {
                continue;
            }
            for ((wanted, own), near) in wanted.iter().zip(next).zip(&mut near) {
                let Some(wanted) = wanted else { continue };
                let score = dot(wanted, &vector);
                if score >= similar && own.id != row.memory_id {
                    near.push((score, row.memory_id.clone()));
                }
            }
        }
    }
    Ok(next
        .iter()
        .zip(near)
        .map(|(own, mut near)| {
            if several.contains(&own.id) {
                return None;
            }
            near.retain(|(_, id)| !several.contains(id));
            near.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            near.truncate(NEAREST);
            Some(near.into_iter().map(|(_, id)| id).collect())
        })
        .collect())
}

/// Read a memory the consolidator may touch. `None` for any other: an
/// instruction (B-9), a correction, a conversation turn, one with media, and
/// one that is no longer active or is due to expire.
async fn load(
    store: &StoreHandle,
    scope: &Scope,
    seen: &mut BTreeMap<String, Option<Read>>,
    id: &str,
    now: UnixSeconds,
) -> Result<Option<Read>, Error> {
    if let Some(read) = seen.get(id) {
        return Ok(read.clone());
    }
    let rows: Vec<ReadRow> = store
        .query_consistent(
            format!(
                "SELECT record, valid_until, ({SETTLED} AND NOT {}) AS settled FROM memory
                 WHERE scope_id = ?1 AND id = ?2",
                undone("")
            ),
            vec![Value::from(&ScopeId::of(scope)), Value::from(id)],
        )
        .await?;
    let at = sql_seconds(now)?;
    let mut read = None;
    if let Some(row) = rows.into_iter().next() {
        let memory: Memory = serde_json::from_str(&row.record)
            .map_err(|_| Error::Integrity(format!("memory {id} does not decode")))?;
        let usable = memory.status == Status::Active
            && !matches!(memory.trust, TrustClass::Instruction { .. })
            && memory.kind != MemoryKind::Correction
            // Two digests look alike and never say the same (D-31).
            && !is_digest(&memory)
            && memory.provenance.conversation.is_none()
            && memory.body.media.is_empty()
            && row.valid_until.is_none_or(|until| until > at);
        if usable {
            read = Some(Read {
                memory,
                record: row.record,
                valid_until: row.valid_until,
                settled: row.settled != 0,
            });
        }
    }
    seen.insert(id.to_owned(), read.clone());
    Ok(read)
}

/// Whether two memories may be merged without a person (B-3, D-28).
fn says_the_same(earlier: &Read, later: &Read, confirm: usize) -> bool {
    earlier.settled
        && later.settled
        && earlier.memory.trust == later.memory.trust
        && earlier.valid_until == later.valid_until
        && earlier.memory.body.title == later.memory.body.title
        && same_words(&earlier.memory.body.text, &later.memory.body.text, confirm)
}

/// Whether the words two texts share in the same order are at least `confirm`
/// thousandths of both, and none of the others is a number or a negation.
fn same_words(a: &str, b: &str, confirm: usize) -> bool {
    /// Past this many words only equal texts are the same.
    const COMPARED: usize = 1000;
    let (a, b) = (words(a), words(b));
    if a == b {
        return !a.is_empty();
    }
    if confirm >= 1000 || a.len().max(b.len()) > COMPARED {
        return false;
    }
    // The longest common subsequence, and which words are outside it.
    let width = b.len() + 1;
    let mut length = vec![0_usize; (a.len() + 1) * width];
    let at = |i: usize, j: usize| i * width + j;
    let get = |length: &[usize], index: usize| length.get(index).copied().unwrap_or(0);
    for (i, left) in a.iter().enumerate().rev() {
        for (j, right) in b.iter().enumerate().rev() {
            let best = if left == right {
                get(&length, at(i + 1, j + 1)) + 1
            } else {
                get(&length, at(i + 1, j)).max(get(&length, at(i, j + 1)))
            };
            if let Some(slot) = length.get_mut(at(i, j)) {
                *slot = best;
            }
        }
    }
    let shared = get(&length, 0);
    if 2 * shared * 1000 < confirm * (a.len() + b.len()) {
        return false;
    }
    let (mut i, mut j) = (0, 0);
    while let (Some(left), Some(right)) = (a.get(i), b.get(j)) {
        if left == right {
            (i, j) = (i + 1, j + 1);
        } else if get(&length, at(i + 1, j)) >= get(&length, at(i, j + 1)) {
            if decisive(left) {
                return false;
            }
            i += 1;
        } else {
            if decisive(right) {
                return false;
            }
            j += 1;
        }
    }
    let rest = a.iter().skip(i).chain(b.iter().skip(j));
    !rest.into_iter().any(|word| decisive(word))
}

fn decisive(word: &str) -> bool {
    word.chars().any(char::is_numeric)
        || NEGATIONS.contains(&word)
        || word.ends_with("n't")
        || word.ends_with("n\u{2019}t")
}

/// The words of a text in lower case, without the punctuation that ends a
/// sentence or quotes. A sign or a currency stays: `-5` is not `5`.
fn words(text: &str) -> Vec<String> {
    let quiet = |char: char| ".,;:!?\"'()“”‘’".contains(char);
    text.split_whitespace()
        .map(|word| word.trim_matches(quiet).to_lowercase())
        .filter(|word| !word.is_empty() && !FILLERS.contains(&word.as_str()))
        .collect()
}

/// The subject of the review item that would ask about two memories.
fn in_order(one: &Memory, other: &Memory) -> String {
    let (earlier, later) = if age(one) < age(other) {
        (one, other)
    } else {
        (other, one)
    };
    pair_subject(earlier.id, later.id)
}

/// Those of `subjects` that a person answered with `distinct` (D-44).
async fn kept_apart(
    store: &StoreHandle,
    scope_id: &ScopeId,
    subjects: Vec<String>,
) -> Result<BTreeSet<String>, Error> {
    if subjects.is_empty() {
        return Ok(BTreeSet::new());
    }
    let rows: Vec<SubjectRow> = store
        .query_consistent(
            "SELECT DISTINCT subject FROM review_item
             WHERE scope_id = ?1 AND kind = 'near_duplicate' AND state = 'resolved'
               AND resolution = 'distinct'
               AND subject IN (SELECT value FROM json_each(?2))",
            vec![
                Value::from(scope_id),
                Value::from(serde_json::json!(subjects).to_string()),
            ],
        )
        .await?;
    Ok(rows.into_iter().map(|row| row.subject).collect())
}

/// Drop the pairs a person was already asked about, whatever the answer.
async fn forget_answered(
    store: &StoreHandle,
    scope_id: &ScopeId,
    pairs: &mut BTreeSet<(MemoryId, MemoryId)>,
) -> Result<(), Error> {
    if pairs.is_empty() {
        return Ok(());
    }
    let subjects: Vec<String> = pairs.iter().map(|(a, b)| pair_subject(*a, *b)).collect();
    let asked: Vec<SubjectRow> = store
        .query_consistent(
            "SELECT DISTINCT subject FROM review_item
             WHERE scope_id = ?1 AND kind = 'near_duplicate' AND state IN ('open', 'resolved')
               AND subject IN (SELECT value FROM json_each(?2))",
            vec![
                Value::from(scope_id),
                Value::from(serde_json::json!(subjects).to_string()),
            ],
        )
        .await?;
    let asked: BTreeSet<String> = asked.into_iter().map(|row| row.subject).collect();
    pairs.retain(|(a, b)| !asked.contains(&pair_subject(*a, *b)));
    Ok(())
}

/// Ask a person about a pair, while both are active.
fn ask(
    scope: &Scope,
    earlier: MemoryId,
    later: MemoryId,
    now: UnixSeconds,
) -> Result<Statement, Error> {
    Ok(Statement::with_params(
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         SELECT ?2, ?1, ?3, ?4, ?5, 'open'
         WHERE (SELECT COUNT(*) FROM memory
                WHERE scope_id = ?1 AND id IN (?6, ?7) AND status = 'active') = 2
         ON CONFLICT DO NOTHING",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(format!("rvw-{}", Uuid::now_v7().simple())),
            Value::from(ReviewKind::NearDuplicate.label()),
            Value::from(pair_subject(earlier, later)),
            Value::Integer(sql_seconds(now)?),
            Value::from(earlier.to_string()),
            Value::from(later.to_string()),
        ],
    ))
}

/// Supersede one memory by the earlier one that says the same.
async fn merge_one(
    store: &StoreHandle,
    scope: &Scope,
    run: &CurationRun,
    decision: &Decision,
    merge: Merge,
    now: UnixSeconds,
) -> Result<(), Error> {
    let id = merge.later.memory.id;
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    for memory in [id, merge.earlier] {
        txn.push(still_settled(&ScopeId::of(scope), memory));
    }
    stage_supersede(
        &mut txn,
        scope,
        merge.later.memory,
        &merge.later.record,
        merge.earlier,
        now,
    )?;
    for memory in [id, merge.earlier] {
        DecisionRefRepo::stage(
            &mut txn,
            scope,
            memory,
            decision.id.as_str(),
            RefKind::Curate,
            now,
        );
    }
    let action = RunAction {
        action: ActionKind::Supersede,
        subject_kind: SubjectKind::Memory,
        subject: id.to_string(),
        prior: Some(Status::Active.into()),
        new: Status::Superseded(merge.earlier).into(),
    };
    CurationRepo::stage_action(&mut txn, scope, &run.id, &action, now)?;
    commit(store, scope, run, txn).await
}

#[cfg(test)]
mod tests {
    use super::same_words;

    #[test]
    fn only_the_same_words_in_the_same_order_are_the_same() {
        let same = |a, b| same_words(a, b, 1000);
        assert!(same("The office is in Oslo.", "the office is in oslo"));
        assert!(same("Office is in “Oslo”", "An office is in the Oslo!"));
        for (a, b) in [
            ("Alice pays Bob", "Bob pays Alice"),
            ("Flight to Oslo", "Flight from Oslo"),
            ("It is -5 degrees", "It is 5 degrees"),
            ("Alice likes red tea", "Alice likes green tea"),
            ("", "."),
        ] {
            assert!(!same(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn a_lower_bound_still_keeps_numbers_and_negations_apart() {
        let same = |a, b| same_words(a, b, 700);
        assert!(same(
            "Alice always drinks green tea at work",
            "Alice drinks green tea at work"
        ));
        assert!(!same(
            "Alice drinks 2 cups of tea",
            "Alice drinks 3 cups of tea"
        ));
        assert!(!same(
            "Alice does drink tea at work",
            "Alice does not drink tea at work"
        ));
        assert!(!same(
            "Alice can drink tea at work",
            "Alice can't drink tea at work"
        ));
        // The typographic apostrophe is another character, and counts as well.
        assert!(!same(
            "Alice can drink tea at work",
            "Alice can\u{2019}t drink tea at work"
        ));
        assert!(!same("Alice likes tea", "Bob sold a boat"));
    }
}

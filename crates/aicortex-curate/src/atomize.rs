//! The atomizer (spec 034 B-2, D-23, D-24): a long memory becomes a set of
//! memories that each make one claim. The original stays, superseded, and
//! every part names it in `derived_from`.

use std::collections::{BTreeMap, BTreeSet};

use aicortex_gate::{Candidate, Gate, Origin, Verdict};
use aicortex_store::curation_runs::{
    ActionKind, CurationRun, CurationState, Retirement, RunAction, RunPlan, SubjectKind,
};
use aicortex_store::curation_tables::{ATOMIZER, DIGESTER, Position, Worker};
use aicortex_store::{
    Captured, Counters, CurationRepo, DecisionOutbox, DecisionRefRepo, Lifecycle, MemoryRepo,
    RefKind, ScopeId, fingerprint,
};
use aicortex_types::{
    ExtractorVersion, Memory, MemoryBody, MemoryId, MemoryParts, Scope, Status, TrustClass,
};
use rahi_ledger::Decision;
use rahi_store::{Envelope, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Revision, UnixSeconds};
use serde::Deserialize;

use crate::review::{load, memory_update, sql_seconds};
use crate::split::split;
use crate::undo::{NOT_OF_ENRICH, undone};
use crate::worker::{
    Next, Pass, Planned, SETTLED, admit, decision, end_abandoned, finish, lease_key, next_plan,
    still_settled,
};

/// The most memories one run splits.
pub const ATOMIZE_BATCH: u32 = 25;

/// The most memories one pass looks at to fill its batch.
const MAX_READ: usize = 200;

/// The memories a split could help (D-23), with [`SETTLED`] and an order that
/// only grows still to follow.
const LONG_SQL: &str = "SELECT id, valid_until FROM memory
    WHERE scope_id = ?1 AND status = 'active' AND trust IN ('evidence', 'assertion')
      AND kind <> 'correction' AND body_bytes > ?2
      AND (valid_until IS NULL OR valid_until > ?3)
      AND json_extract(record, '$.provenance.conversation') IS NULL
      AND COALESCE(json_array_length(record, '$.body.media'), 0) = 0
      AND COALESCE(json_extract(record, '$.provenance.extractor.name'), '') NOT IN (?4, ?6)
      AND id > ?5 AND id <= ?7";

/// After every id.
const LAST_ID: &str = "~";

#[derive(Deserialize)]
struct LongRow {
    id: String,
    valid_until: Option<i64>,
}

/// Sizes in bytes, from the worker's thresholds.
struct Sizes {
    over: i64,
    min: usize,
    max: usize,
}

impl Sizes {
    fn of(thresholds: &BTreeMap<String, i64>) -> Self {
        let read = |name: &str, default: i64| {
            let value = thresholds.get(name).copied().unwrap_or(default);
            if value > 0 { value } else { default }
        };
        let size = |value: i64| usize::try_from(value).unwrap_or(usize::MAX / 4);
        let max = read("atomize_max_bytes", 600);
        Self {
            // A text that fits one part is never split.
            over: read("atomize_over_bytes", 1200).max(max),
            min: size(read("atomize_min_bytes", 80)),
            max: size(max),
        }
    }
}

/// One memory, as it was read, and the memories it becomes.
struct Split {
    memory: Memory,
    record: String,
    valid_until: Option<UnixSeconds>,
    parts: Vec<Part>,
}

enum Part {
    /// A memory to make.
    New(Box<Candidate>),
    /// An active memory that says the same already.
    Held(MemoryId),
}

struct Splits {
    plan: RunPlan,
    splits: Vec<Split>,
    /// The last memory looked at, where the next pass goes on (D-25). Absent
    /// when a whole round found nothing to split.
    position: Option<Position>,
    /// Whether the pass stopped before it came to the end of the scope.
    more: bool,
}

impl Planned for Splits {
    fn plan(&self) -> &RunPlan {
        &self.plan
    }

    fn is_idle(&self) -> bool {
        self.position.is_none()
    }
}

/// Split one bounded batch of the scope's long memories at `now`.
///
/// # Errors
///
/// [`Error::Conflict`] when another pass took the lease over; the store's
/// error otherwise.
pub async fn atomize(store: &StoreHandle, scope: &Scope, now: UnixSeconds) -> Result<Pass, Error> {
    let config = CurationRepo::config(store, scope, Worker::Atomize).await?;
    if !config.enabled {
        return Ok(Pass::Off);
    }
    let lease = store
        .lease(&lease_key(&ScopeId::of(scope), Worker::Atomize))
        .await?;
    let result = under_lease(store, scope, &Sizes::of(&config.thresholds), now).await;
    lease.release().await;
    result
}

async fn under_lease(
    store: &StoreHandle,
    scope: &Scope,
    sizes: &Sizes,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    end_abandoned(store, scope, Worker::Atomize, now).await?;
    let next = next_plan(store, scope, Worker::Atomize, ATOMIZE_BATCH, now, |limit| {
        long(store, scope, sizes, limit, now)
    })
    .await?;
    let (planned, limit) = match next {
        Next::Plan(planned, limit) => (planned, limit),
        Next::End(pass) => return Ok(pass),
    };
    // A pass that only reads costs one unit.
    let units = u32::try_from(planned.splits.len()).unwrap_or(limit).max(1);
    let run = match admit(store, scope, &planned.plan, units, now).await? {
        Ok(run) => run,
        Err(pass) => return Ok(pass),
    };
    let Some(by) = CurationRepo::configured_by(store, scope, Worker::Atomize).await? else {
        return finish(store, scope, &run, CurationState::Failed, false, now).await;
    };
    let decision = decision(scope, &run, &by);
    for split in planned.splits {
        split_one(store, scope, &run, &decision, split, now).await?;
    }
    if let Some(position) = &planned.position {
        let mut txn = TxnBuilder::new();
        CurationRepo::stage_position(&mut txn, scope, &run.id, position)?;
        store.txn(txn.into_statements()).await?;
    }
    let state = CurationState::Completed;
    finish(store, scope, &run, state, planned.more, now).await
}

/// The plan to split at most `limit` long memories, in the order of their ids
/// from where the last pass stopped, and once round to there.
async fn long(
    store: &StoreHandle,
    scope: &Scope,
    sizes: &Sizes,
    limit: u32,
    now: UnixSeconds,
) -> Result<Splits, Error> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let gate = Gate::standard();
    let mut splits: Vec<Split> = Vec::new();
    let mut creations = 0_u32;
    let from = CurationRepo::position(store, scope, Worker::Atomize)
        .await?
        .id;
    let mut position = None;
    let mut read = 0;
    let mut full = false;
    // The ids after the kept one, then those up to it.
    let mut spans = vec![(String::new(), from.clone()), (from, LAST_ID.to_owned())];
    while !full && let Some((after, end)) = spans.pop() {
        let mut after = after;
        while !full {
            let rows: Vec<LongRow> = store
                .query_consistent(
                    format!(
                        "{LONG_SQL} AND {SETTLED} AND NOT {} ORDER BY id LIMIT 50",
                        undone(NOT_OF_ENRICH)
                    ),
                    vec![
                        Value::from(&ScopeId::of(scope)),
                        Value::Integer(sizes.over),
                        Value::Integer(sql_seconds(now)?),
                        Value::from(ATOMIZER),
                        Value::from(after.as_str()),
                        Value::from(DIGESTER),
                        Value::from(end.as_str()),
                    ],
                )
                .await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                if full {
                    break;
                }
                read += 1;
                after.clone_from(&row.id);
                position = Some(Position {
                    at: 0,
                    id: row.id.clone(),
                });
                if let Some((split, new)) = plan_one(store, scope, &gate, row, sizes, now).await? {
                    creations = creations.saturating_add(new);
                    splits.push(split);
                }
                full = splits.len() == limit || read == MAX_READ;
            }
        }
    }
    // Once the pass has come round to the start of the scope, nothing calls
    // for another at once.
    let more = full && (splits.len() == limit || !spans.is_empty());
    if !full && splits.is_empty() {
        position = None;
    }
    let retirements: BTreeSet<Retirement> = splits
        .iter()
        .map(|split| Retirement {
            action: ActionKind::Supersede,
            subject_kind: SubjectKind::Memory,
            subject: split.memory.id.to_string(),
            successor: None,
        })
        .collect();
    Ok(Splits {
        plan: RunPlan {
            worker: Worker::Atomize,
            retirements,
            creations,
            partial: false,
            unproven_empty: false,
        },
        splits,
        position,
        more,
    })
}

/// How `row` is split and how many memories that makes, if it can be.
async fn plan_one(
    store: &StoreHandle,
    scope: &Scope,
    gate: &Gate,
    row: LongRow,
    sizes: &Sizes,
    now: UnixSeconds,
) -> Result<Option<(Split, u32)>, Error> {
    let id = MemoryId::parse(&row.id)
        .map_err(|_| Error::Integrity("a long memory's id does not parse".to_owned()))?;
    let Some((memory, record)) = load(store, scope, id).await? else {
        return Ok(None);
    };
    let Some((parts, new)) = parts_of(store, scope, gate, &memory, sizes, now).await? else {
        return Ok(None);
    };
    let valid_until = row
        .valid_until
        .and_then(|until| u64::try_from(until).ok())
        .map(UnixSeconds::new);
    let split = Split {
        memory,
        record,
        valid_until,
        parts,
    };
    Ok(Some((split, new)))
}

/// The parts `memory` becomes and how many of them are new to the scope.
/// `None` when it is to be left alone: one of its parts would not be admitted,
/// or is a memory that is no longer active, so splitting would take that
/// claim out of recall (D-23).
async fn parts_of(
    store: &StoreHandle,
    scope: &Scope,
    gate: &Gate,
    memory: &Memory,
    sizes: &Sizes,
    now: UnixSeconds,
) -> Result<Option<(Vec<Part>, u32)>, Error> {
    // B-9: what a client may act on is never rewritten by a curator.
    if memory.status != Status::Active || matches!(memory.trust, TrustClass::Instruction { .. }) {
        return Ok(None);
    }
    let extractor = ExtractorVersion::new(ATOMIZER, "1")
        .map_err(|error| Error::Integrity(error.to_string()))?;
    let repo = MemoryRepo::new();
    let mut seen = BTreeSet::new();
    let mut parts = Vec::new();
    let mut new = 0_u32;
    for text in split(&memory.body.text, sizes.min, sizes.max) {
        let digest = fingerprint::of_text(scope, memory.kind, text);
        if !seen.insert(digest.clone()) {
            continue;
        }
        let mut body = MemoryBody::text(text);
        body.title.clone_from(&memory.body.title);
        let mut provenance = memory.provenance.clone();
        provenance.ingested_at = now;
        provenance.spans = Vec::new();
        let candidate = Candidate::new(
            MemoryParts {
                id: MemoryId::now_v7(),
                scope: scope.clone(),
                kind: memory.kind,
                body,
                actor: memory.actor.clone(),
                provenance: provenance.derived(vec![memory.id], extractor.clone()),
                trust: memory.trust.clone(),
                importance: memory.importance,
                created: memory.created,
            },
            Origin::Authenticated,
        );
        if !matches!(gate.evaluate(&candidate), Verdict::Admit(_)) {
            return Ok(None);
        }
        let part = match repo.fingerprint_holder(store, scope, &digest).await? {
            None => {
                new = new.saturating_add(1);
                Part::New(Box::new(candidate))
            }
            Some(held) => {
                let active = load(store, scope, held)
                    .await?
                    .is_some_and(|(held, _)| held.status == Status::Active);
                if !active || held == memory.id {
                    return Ok(None);
                }
                Part::Held(held)
            }
        };
        parts.push(part);
    }
    Ok((!parts.is_empty()).then_some((parts, new)))
}

/// Create the parts of one memory and supersede it, in one transaction.
async fn split_one(
    store: &StoreHandle,
    scope: &Scope,
    run: &CurationRun,
    decision: &Decision,
    split: Split,
    now: UnixSeconds,
) -> Result<(), Error> {
    let scope_id = ScopeId::of(scope);
    let gate = Gate::standard();
    let lifecycle = Lifecycle::new();
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    txn.push(still_settled(&scope_id, split.memory.id));
    let mut first = None;
    for part in &split.parts {
        let part = match part {
            Part::New(part) => part,
            Part::Held(id) => {
                txn.push(still_active(&scope_id, *id));
                first.get_or_insert(*id);
                continue;
            }
        };
        let verdict = gate.evaluate(part);
        let Some(admitted) = verdict.admitted() else {
            return Ok(());
        };
        let id = admitted.memory().id;
        let work = Envelope::new(
            "memory",
            Some(scope.owner.as_str().to_owned()),
            id.to_string(),
            Revision::new(1),
        );
        let captured = match lifecycle.capture(store, &mut txn, admitted, &work).await {
            // The memory that held this text is gone: planned again later.
            Err(Error::Conflict(_)) => return Ok(()),
            other => other?,
        };
        // A memory with this text came since the plan: planned again later.
        let Captured::Inserted(id) = captured else {
            return Ok(());
        };
        first.get_or_insert(id);
        Lifecycle::set_valid_until(&mut txn, scope, id, split.valid_until);
        let action = RunAction {
            action: ActionKind::Create,
            subject_kind: SubjectKind::Memory,
            subject: id.to_string(),
            prior: None,
            new: Status::Active.into(),
        };
        CurationRepo::stage_action(&mut txn, scope, &run.id, &action, now)?;
        reference(&mut txn, scope, id, decision, now);
    }
    let Some(first) = first else { return Ok(()) };
    let mut memory = split.memory;
    let prior = memory.status;
    memory.status = Status::Superseded(first);
    memory.updated = now;
    txn.push(memory_update(
        &scope_id,
        &memory,
        prior.label(),
        &split.record,
    )?);
    txn.push(Statement::with_params(
        "UPDATE memory SET superseded_by = ?3 WHERE scope_id = ?1 AND id = ?2",
        vec![
            Value::from(&scope_id),
            Value::from(memory.id.to_string()),
            Value::from(first.to_string()),
        ],
    ));
    Counters::adjust(&mut txn, &scope_id, memory.kind, &prior, -1);
    Counters::adjust(&mut txn, &scope_id, memory.kind, &memory.status, 1);
    reference(&mut txn, scope, memory.id, decision, now);
    let action = RunAction {
        action: ActionKind::Supersede,
        subject_kind: SubjectKind::Memory,
        subject: memory.id.to_string(),
        prior: Some(prior.into()),
        new: memory.status.into(),
    };
    CurationRepo::stage_action(&mut txn, scope, &run.id, &action, now)?;
    crate::worker::commit(store, scope, run, txn).await
}

/// Refuse the transaction when a memory that stands for a part is no longer
/// active.
fn still_active(scope_id: &ScopeId, id: MemoryId) -> Statement {
    Statement::with_params(
        "UPDATE memory SET status = CASE WHEN status = 'active' THEN status END
         WHERE scope_id = ?1 AND id = ?2",
        vec![Value::from(scope_id), Value::from(id.to_string())],
    )
}

fn reference(
    txn: &mut TxnBuilder,
    scope: &Scope,
    id: MemoryId,
    decision: &Decision,
    now: UnixSeconds,
) {
    DecisionRefRepo::stage(txn, scope, id, decision.id.as_str(), RefKind::Curate, now);
}

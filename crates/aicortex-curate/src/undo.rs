//! Undoing a run (spec 034 B-7, FR-004, D-29): what a curator retired comes
//! back with the status it had.

use aicortex_store::curation_runs::{ActionKind, CurationState, SubjectKind};
use aicortex_store::{
    Counters, CurationRepo, DecisionOutbox, DecisionRefRepo, EmbeddingTarget, ReasonCode, RefKind,
    ScopeId,
};
use aicortex_types::{MemoryId, Scope, Status};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};

use crate::edges::{edge_back, edge_is_active, stage_edges_back};
use crate::review::{load, memory_update, stage_embedding};

/// The Decision kind of an undo.
pub const KIND_UNDO: &str = "curation.undo";

/// How long after it started a run can be undone: 30 days.
pub const UNDO_WINDOW_SECS: u64 = 30 * 86_400;

/// The condition that a person undid what a curator did to a memory, which a
/// curator then does not do again by itself (D-29).
///
/// As [`crate::worker::SETTLED`], it goes into a statement that reads the row
/// `memory` and binds `?1` to the id of its scope. `and` is one more condition
/// on `d`, the reference to the undo.
pub(crate) fn undone(and: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM decision_ref d
         WHERE d.scope_id = ?1 AND d.memory_id = memory.id
           AND substr(d.decision_id, 1, 14) = '{KIND_UNDO}-' {and})"
    )
}

/// What an undo did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undone {
    /// The Decision that records it.
    pub decision: DecisionId,
    /// How many memories, or edges, came back now. One that an earlier call brought back
    /// is not counted again.
    pub restored: u32,
    /// How many memories the run had made are expired now.
    pub withdrawn: u32,
    /// What was left as it is, by id: it changed after the run.
    pub left: Vec<String>,
}

/// Undo `run` as the scope's owner.
///
/// Each memory comes back in a transaction of its own, the last change first,
/// so repeating an undo that was interrupted finishes it.
///
/// # Errors
///
/// [`Error::Unauthorized`] when `by` does not own the scope;
/// [`Error::NotFound`] when the scope holds no such run; [`Error::Conflict`]
/// when it has not ended, changed nothing, or is older than
/// [`UNDO_WINDOW_SECS`]; the store's error.
pub async fn undo(
    store: &StoreHandle,
    scope: &Scope,
    run: &str,
    by: &Sub,
    now: UnixSeconds,
) -> Result<Undone, Error> {
    if *by != scope.owner {
        return Err(Error::Unauthorized(
            "only the scope's owner undoes a curation run".to_owned(),
        ));
    }
    let found = CurationRepo::run(store, scope, run)
        .await?
        .ok_or_else(|| Error::NotFound(format!("curation run {run} is not in this scope")))?;
    if matches!(found.state, CurationState::Running | CurationState::Held) {
        return Err(Error::Conflict(format!(
            "curation run {run} is {} and has nothing to undo yet",
            found.state.label()
        )));
    }
    if now.get().saturating_sub(found.started.get()) > UNDO_WINDOW_SECS {
        return Err(Error::Conflict(format!(
            "curation run {run} is more than {} days old and can no longer be undone",
            UNDO_WINDOW_SECS / 86_400
        )));
    }
    let mut actions = Vec::new();
    let mut after = 0;
    loop {
        let page = CurationRepo::actions(store, scope, run, after).await?;
        let Some(last) = page.last() else { break };
        after = last.seq;
        actions.extend(page.into_iter().map(|recorded| recorded.action));
    }
    if actions.is_empty() {
        return Err(Error::Conflict(format!(
            "curation run {run} changed nothing"
        )));
    }
    let decision = Decision::new(
        DecisionId::new(format!("{KIND_UNDO}-{run}")),
        DecisionKind::new(KIND_UNDO),
        by.clone(),
        Outcome::Allow,
        "a person undid a curation run",
    )
    .with_payload(serde_json::json!({
        "scope": scope.to_string(),
        "reason_code": ReasonCode::CurationUndo.label(),
        "run": run,
        "worker": found.worker.label(),
    }));
    let mut done = Undone {
        decision: decision.id.clone(),
        restored: 0,
        withdrawn: 0,
        left: Vec::new(),
    };
    for action in actions.into_iter().rev() {
        let made = action.action == ActionKind::Create;
        if action.subject_kind == SubjectKind::Edge && action.action == ActionKind::Supersede {
            if edge_back(store, scope, &decision, &action.subject, now).await? {
                done.restored = done.restored.saturating_add(1);
            } else if !edge_is_active(store, scope, &action.subject).await? {
                done.left.push(action.subject);
            }
            continue;
        }
        let undoes = action.subject_kind == SubjectKind::Memory
            && (made
                || matches!(action.action, ActionKind::Supersede | ActionKind::Expire)
                    && action.prior == Some(Status::Active.into()));
        let id = MemoryId::parse(&action.subject).ok().filter(|_| undoes);
        let Some(id) = id else {
            done.left.push(action.subject);
            continue;
        };
        let undone = if made {
            withdraw(store, scope, &decision, id, found.started, now).await?
        } else {
            restore(store, scope, &decision, id, &action.new, now).await?
        };
        match undone {
            Restored::Now if made => done.withdrawn = done.withdrawn.saturating_add(1),
            Restored::Now => done.restored = done.restored.saturating_add(1),
            Restored::Before => {}
            Restored::Not => done.left.push(action.subject),
        }
    }
    Ok(done)
}

enum Restored {
    Now,
    Before,
    Not,
}

/// Make the memory `id` active again if it is still as the run left it.
async fn restore(
    store: &StoreHandle,
    scope: &Scope,
    decision: &Decision,
    id: MemoryId,
    left: &aicortex_store::curation_runs::Mark,
    now: UnixSeconds,
) -> Result<Restored, Error> {
    let Some((mut memory, record)) = load(store, scope, id).await? else {
        return Ok(Restored::Not);
    };
    if memory.status == Status::Active {
        return Ok(Restored::Before);
    }
    if *left != memory.status.into() {
        return Ok(Restored::Not);
    }
    let scope_id = ScopeId::of(scope);
    let target = EmbeddingTarget::observe(store).await?;
    let prior = memory.status;
    memory.status = Status::Active;
    memory.updated = now;
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    txn.push(memory_update(&scope_id, &memory, prior.label(), &record)?);
    txn.push(Statement::with_params(
        "UPDATE memory SET superseded_by = NULL WHERE scope_id = ?1 AND id = ?2",
        vec![Value::from(&scope_id), Value::from(id.to_string())],
    ));
    Counters::adjust(&mut txn, &scope_id, memory.kind, &prior, -1);
    Counters::adjust(&mut txn, &scope_id, memory.kind, &memory.status, 1);
    // It backs again what no memory backed without it (D-41).
    stage_edges_back(&mut txn, &scope_id, &id.to_string());
    // A new model may have been adopted while it was retired.
    stage_embedding(&mut txn, &scope_id, id, &target, now)?;
    DecisionRefRepo::stage(
        &mut txn,
        scope,
        id,
        decision.id.as_str(),
        RefKind::Curate,
        now,
    );
    match store.txn(txn.into_statements()).await {
        // It changed since it was read.
        Err(Error::Conflict(_)) => Ok(Restored::Not),
        other => other.map(|_| Restored::Now),
    }
}

/// Expire the memory `id` that a run made, while nobody has changed it since
/// (D-29). A run writes every memory at the time it started.
async fn withdraw(
    store: &StoreHandle,
    scope: &Scope,
    decision: &Decision,
    id: MemoryId,
    made: UnixSeconds,
    now: UnixSeconds,
) -> Result<Restored, Error> {
    let Some((mut memory, record)) = load(store, scope, id).await? else {
        return Ok(Restored::Not);
    };
    match memory.status {
        Status::Expired => return Ok(Restored::Before),
        Status::Active if memory.updated <= made => {}
        _ => return Ok(Restored::Not),
    }
    let scope_id = ScopeId::of(scope);
    let prior = memory.status;
    memory.status = Status::Expired;
    memory.updated = now;
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    txn.push(memory_update(&scope_id, &memory, prior.label(), &record)?);
    Counters::adjust(&mut txn, &scope_id, memory.kind, &prior, -1);
    Counters::adjust(&mut txn, &scope_id, memory.kind, &memory.status, 1);
    DecisionRefRepo::stage(
        &mut txn,
        scope,
        id,
        decision.id.as_str(),
        RefKind::Curate,
        now,
    );
    match store.txn(txn.into_statements()).await {
        // It changed since it was read.
        Err(Error::Conflict(_)) => Ok(Restored::Not),
        other => other.map(|_| Restored::Now),
    }
}

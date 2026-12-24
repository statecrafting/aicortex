//! Enrichment (spec 034 B-4, D-33): so far, the end a memory's own text states.
//!
//! The end is a column of the memory, so its body, its record and the time it
//! last changed stay as they are.

use std::collections::BTreeSet;

use aicortex_store::curation_runs::{
    ActionKind, CurationRun, CurationState, Mark, RunAction, RunPlan, SubjectKind,
};
use aicortex_store::curation_tables::{Position, Worker};
use aicortex_store::{CurationRepo, DecisionOutbox, DecisionRefRepo, Lifecycle, RefKind, ScopeId};
use aicortex_types::{Memory, MemoryId, Scope, Status, TrustClass};
use chrono::{NaiveDate, NaiveTime};
use rahi_ledger::Decision;
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::digest::is_digest;
use crate::review::sql_seconds;
use crate::undo::{OF_ENRICH, undone};
use crate::worker::{
    Next, Pass, Planned, admit, commit, decision, end_abandoned, finish, lease_key, next_plan,
};

/// The most memories one run reads.
pub const ENRICH_BATCH: u32 = 100;

/// The threshold that lets the worker set ends: 1 does, and anything else, or
/// nothing, does not.
pub const STATED_ENDS: &str = "enrich_stated_ends";

/// What the text must say right before the date.
const FORMS: [&str; 2] = ["valid until ", "expires on "];

/// Words that may turn the statement around, wherever they stand.
const NEGATIONS: [&str; 6] = ["no", "not", "never", "none", "without", "cannot"];

/// A memory is read only when it is this old, so that one written in the same
/// second cannot be passed over.
const SETTLED_SECS: i64 = 60;

/// The next memories after a position, in the order they last changed or came
/// in, so one a person admits or brings back is read again.
const NEXT_SQL: &str = "SELECT memory.id AS id, memory.record AS record,
        MAX(memory.updated, p.ingested_at) AS at,
        (memory.status = 'active' AND memory.valid_until IS NULL AND NOT {undone}) AS open
    FROM memory JOIN provenance p ON p.scope_id = memory.scope_id AND p.memory_id = memory.id
    WHERE memory.scope_id = ?1 AND memory.status <> 'erased'
      AND (MAX(memory.updated, p.ingested_at), memory.id) > (?2, ?3)
      AND MAX(memory.updated, p.ingested_at) <= ?4
    ORDER BY at, id LIMIT ?5";

#[derive(Deserialize)]
struct NextRow {
    id: String,
    record: String,
    at: i64,
    open: i64,
}

/// A memory whose text states its end.
struct Stated {
    id: MemoryId,
    record: String,
    end: UnixSeconds,
}

struct Reading {
    plan: RunPlan,
    stated: Vec<Stated>,
    /// The last memory read; absent when there was none.
    position: Option<Position>,
    read: u32,
}

impl Planned for Reading {
    fn plan(&self) -> &RunPlan {
        &self.plan
    }

    fn is_idle(&self) -> bool {
        self.position.is_none()
    }
}

/// Read one bounded batch of the scope's memories at `now` and set the end of
/// each one whose text states it.
///
/// # Errors
///
/// [`Error::Conflict`] when another pass took the lease over; the store's
/// error otherwise.
pub async fn enrich(store: &StoreHandle, scope: &Scope, now: UnixSeconds) -> Result<Pass, Error> {
    let config = CurationRepo::config(store, scope, Worker::Enrich).await?;
    if !config.enabled {
        return Ok(Pass::Off);
    }
    if config.thresholds.get(STATED_ENDS) != Some(&1) {
        return Ok(Pass::Idle);
    }
    let lease = store
        .lease(&lease_key(&ScopeId::of(scope), Worker::Enrich))
        .await?;
    let result = under_lease(store, scope, now).await;
    lease.release().await;
    result
}

async fn under_lease(store: &StoreHandle, scope: &Scope, now: UnixSeconds) -> Result<Pass, Error> {
    let worker = Worker::Enrich;
    end_abandoned(store, scope, worker, now).await?;
    let next = next_plan(store, scope, worker, ENRICH_BATCH, now, |limit| {
        read(store, scope, limit, now)
    })
    .await?;
    let found = match next {
        Next::Plan(found, _) => found,
        Next::End(pass) => return Ok(pass),
    };
    let run = match admit(store, scope, &found.plan, found.read, now).await? {
        Ok(run) => run,
        Err(pass) => return Ok(pass),
    };
    let Some(by) = CurationRepo::configured_by(store, scope, worker).await? else {
        return finish(store, scope, &run, CurationState::Failed, false, now).await;
    };
    let decision = decision(scope, &run, &by);
    for stated in &found.stated {
        set_end(store, scope, &run, &decision, stated, now).await?;
    }
    if let Some(position) = &found.position {
        let mut txn = TxnBuilder::new();
        CurationRepo::stage_position(&mut txn, scope, &run.id, position)?;
        store.txn(txn.into_statements()).await?;
    }
    let more = found.read == ENRICH_BATCH;
    finish(store, scope, &run, CurationState::Completed, more, now).await
}

/// The next memories, and those among them whose text states an end.
async fn read(
    store: &StoreHandle,
    scope: &Scope,
    limit: u32,
    now: UnixSeconds,
) -> Result<Reading, Error> {
    let from = CurationRepo::position(store, scope, Worker::Enrich).await?;
    let rows: Vec<NextRow> = store
        .query_consistent(
            NEXT_SQL.replace("{undone}", &undone(OF_ENRICH)),
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::Integer(from.at),
                Value::from(from.id),
                Value::Integer(sql_seconds(now)?.saturating_sub(SETTLED_SECS)),
                Value::from(limit),
            ],
        )
        .await?;
    let mut found = Reading {
        plan: RunPlan {
            worker: Worker::Enrich,
            retirements: BTreeSet::new(),
            creations: 0,
            partial: false,
            unproven_empty: false,
        },
        stated: Vec::new(),
        position: None,
        read: 0,
    };
    for row in rows {
        found.read = found.read.saturating_add(1);
        found.position = Some(Position {
            at: row.at,
            id: row.id.clone(),
        });
        if row.open == 0 {
            continue;
        }
        let memory: Memory = serde_json::from_str(&row.record)
            .map_err(|_| Error::Integrity(format!("memory {} does not decode", row.id)))?;
        // In a conversation the words may be about anything; an instruction is
        // a person's own (B-9).
        if matches!(memory.trust, TrustClass::Instruction { .. })
            || memory.provenance.conversation.is_some()
            || is_digest(&memory)
        {
            continue;
        }
        if let Some(end) = stated_end(&memory.body.text)
            && end > now
        {
            found.plan.creations = found.plan.creations.saturating_add(1);
            found.stated.push(Stated {
                id: memory.id,
                record: row.record,
                end,
            });
        }
    }
    Ok(found)
}

/// The end `text` states, the first second after the day: the only date in it, right after one of
/// [`FORMS`], in a text without a negation.
pub(crate) fn stated_end(text: &str) -> Option<UnixSeconds> {
    let text = text.to_ascii_lowercase();
    let is_date = |at: &[u8]| {
        at.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
    };
    let mut dates = text
        .as_bytes()
        .windows(10)
        .enumerate()
        .filter(|(_, window)| is_date(window));
    let (at, _) = dates.next()?;
    if dates.next().is_some() {
        return None;
    }
    let mut words = text.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}');
    if words.any(|word| {
        NEGATIONS.contains(&word) || word.ends_with("n't") || word.ends_with("n\u{2019}t")
    }) {
        return None;
    }
    let (before, rest) = text.split_at_checked(at)?;
    let (date, after) = rest.split_at_checked(10)?;
    let before = FORMS.iter().find_map(|form| before.strip_suffix(form))?;
    // Neither inside a longer word, nor followed by a time or more digits.
    let ends = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '-');
    let mut after = after.chars();
    let next = after.next();
    let follows = after.next().is_some_and(char::is_numeric);
    let more = matches!(next, Some('/' | '.' | ':' | '+')) && follows;
    if !ends(before.chars().next_back()) || !ends(next) || more {
        return None;
    }
    day_after(date)
}

/// The first second after a day written as `YYYY-MM-DD`, in UTC. `None` for a
/// day the calendar does not have, or one before 1970.
fn day_after(date: &str) -> Option<UnixSeconds> {
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let at = date
        .succ_opt()?
        .and_time(NaiveTime::MIN)
        .and_utc()
        .timestamp();
    u64::try_from(at).ok().map(UnixSeconds::new)
}

/// What a run records an end it set as: the memory, and never the date, which
/// is the memory's own text.
fn subject(id: MemoryId) -> String {
    format!("{id}{END}")
}

const END: &str = ":end";

/// The memory that a [`subject`] names.
pub(crate) fn end_set(subject: &str) -> Option<MemoryId> {
    MemoryId::parse(subject.strip_suffix(END)?).ok()
}

/// Set one end, with the run's record of it, the Decision and the reference to
/// it, in one transaction. A memory that changed or got an end since it was
/// read is left alone.
async fn set_end(
    store: &StoreHandle,
    scope: &Scope,
    run: &CurationRun,
    decision: &Decision,
    stated: &Stated,
    now: UnixSeconds,
) -> Result<(), Error> {
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    // A NULL status is refused.
    txn.push(Statement::with_params(
        "UPDATE memory SET status = CASE
             WHEN status = ?3 AND record = ?4 AND valid_until IS NULL THEN status END
         WHERE scope_id = ?1 AND id = ?2",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(stated.id.to_string()),
            Value::from(Status::Active.label()),
            Value::from(stated.record.as_str()),
        ],
    ));
    Lifecycle::set_valid_until(&mut txn, scope, stated.id, Some(stated.end));
    DecisionRefRepo::stage(
        &mut txn,
        scope,
        stated.id,
        decision.id.as_str(),
        RefKind::Curate,
        now,
    );
    let action = RunAction {
        action: ActionKind::Create,
        subject_kind: SubjectKind::Derived,
        subject: subject(stated.id),
        prior: None,
        new: Mark {
            status: "set".to_owned(),
            by: None,
        },
    };
    CurationRepo::stage_action(&mut txn, scope, &run.id, &action, now)?;
    commit(store, scope, run, txn).await
}

#[cfg(test)]
mod tests {
    use super::stated_end;

    /// B-4, D-33: only a plain statement of one date is read as an end.
    #[test]
    fn b4_only_one_plainly_stated_date_is_an_end() {
        for text in [
            "The visitor badge is valid until 2027-03-01.",
            "Expires on 2027-03-01",
            "The badge (valid until 2027-03-01) is blue.",
        ] {
            let end = stated_end(text).map(|end| end.get());
            assert_eq!(end, Some(1_803_945_600), "{text}");
        }
        for text in [
            "The badge is blue.",
            "The badge was made on 2027-03-01.",
            "The badge is not valid until 2027-03-01.",
            "The badge isn't valid until 2027-03-01.",
            "The badge isn\u{2019}t valid until 2027-03-01.",
            "The old badge is invalid until 2027-03-01.",
            "Made 2026-03-01, valid until 2027-03-01.",
            "Valid until 2027-03-01 or 2027-04-01.",
            "Valid until 2027-02-30.",
            "Valid until 2027-03-01T10:00:00Z.",
            "Valid until 2027-03-01/02.",
            "Valid until 2027-03-011.",
            "Valid until about 2027-03-01.",
            "Valid until March 2027.",
        ] {
            assert_eq!(stated_end(text), None, "{text}");
        }
    }
}

//! Enrichment (spec 034 B-4, D-37, D-43): the end a memory's own text states, and
//! the kind it names.
//!
//! The worker changes no memory. It asks a person whether the memory ends on
//! that day, or is of that kind, and only their answer changes it.

use std::collections::BTreeSet;

use aicortex_store::curation_runs::{CurationRun, CurationState, RunPlan};
use aicortex_store::curation_tables::{Position, Worker};
use aicortex_store::{CurationRepo, ScopeId};
use aicortex_types::{Memory, MemoryKind, Scope, TrustClass};
use chrono::{NaiveDate, NaiveTime};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;
use uuid::Uuid;

use crate::digest::is_digest;
use crate::kinds::named_kind;
use crate::review::{ReviewKind, sql_seconds};
use crate::worker::{Pass, admit, end_abandoned, finish, lease_key};

/// The most memories one run reads.
pub const ENRICH_BATCH: u32 = 100;

/// What the text must say right before the date.
const FORMS: [&str; 2] = ["valid until ", "expires on "];

/// Words that may turn the statement around, wherever they stand.
const NEGATIONS: [&str; 6] = ["no", "not", "never", "none", "without", "cannot"];

/// A memory is read only when it is this old, so that one written in the same
/// second cannot be passed over.
const SETTLED_SECS: i64 = 60;

/// The next memories after a position, in the order they last changed or came
/// in, so one a person admits or brings back is read again. One that a person
/// has answered for is not open again: its text is still the same.
const NEXT_SQL: &str = "SELECT memory.id AS id, memory.record AS record,
        MAX(memory.updated, p.ingested_at) AS at,
        (memory.status = 'active' AND memory.valid_until IS NULL AND NOT EXISTS (
            SELECT 1 FROM review_item r WHERE r.scope_id = ?1 AND r.kind = 'stated_end'
                AND r.subject = memory.id AND r.state = 'resolved')) AS end_open,
        (memory.status = 'active' AND NOT EXISTS (
            SELECT 1 FROM review_item r WHERE r.scope_id = ?1 AND r.kind = 'wrong_kind'
                AND r.subject = memory.id AND r.state = 'resolved')) AS kind_open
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
    end_open: i64,
    kind_open: i64,
}

/// A question about a memory, raised by its text.
struct Question {
    kind: ReviewKind,
    id: String,
    record: String,
}

struct Reading {
    plan: RunPlan,
    questions: Vec<Question>,
    /// The last memory read; absent when there was none.
    position: Option<Position>,
    read: u32,
}

/// Read one bounded batch of the scope's memories at `now` and ask a person
/// about each one whose text states its end or names another kind.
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
    // Asking retires nothing, so no plan of it is ever held, and it does not
    // wait for one of the other pass (D-41).
    let found = read(store, scope, ENRICH_BATCH, now).await?;
    if found.position.is_none() {
        return Ok(Pass::Idle);
    }
    let run = match admit(store, scope, &found.plan, found.read, now).await? {
        Ok(run) => run,
        Err(pass) => return Ok(pass),
    };
    let (scope_id, at) = (ScopeId::of(scope), sql_seconds(now)?);
    let mut txn = TxnBuilder::new();
    for question in &found.questions {
        stage_question(&mut txn, &scope_id, &run, question, at);
    }
    if let Some(position) = &found.position {
        CurationRepo::stage_position(&mut txn, scope, &run.id, position)?;
    }
    store.txn(txn.into_statements()).await?;
    let more = found.read == ENRICH_BATCH;
    finish(store, scope, &run, CurationState::Completed, more, now).await
}

/// The next memories, and the questions their texts raise.
async fn read(
    store: &StoreHandle,
    scope: &Scope,
    limit: u32,
    now: UnixSeconds,
) -> Result<Reading, Error> {
    let from = CurationRepo::position(store, scope, Worker::Enrich).await?;
    let rows: Vec<NextRow> = store
        .query_consistent(
            NEXT_SQL,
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
        questions: Vec::new(),
        position: None,
        read: 0,
    };
    for row in rows {
        found.read = found.read.saturating_add(1);
        found.position = Some(Position {
            at: row.at,
            id: row.id.clone(),
        });
        if row.end_open == 0 && row.kind_open == 0 {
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
        let ends = stated_end(&memory.body.text).is_some_and(|end| end > now);
        // A correction is one because of what it corrects, not of its text.
        let named = named_kind(&memory.body.text)
            .is_some_and(|kind| kind != memory.kind && memory.kind != MemoryKind::Correction);
        for (kind, asks) in [
            (ReviewKind::StatedEnd, ends && row.end_open != 0),
            (ReviewKind::WrongKind, named && row.kind_open != 0),
        ] {
            if asks {
                found.questions.push(Question {
                    kind,
                    id: row.id.clone(),
                    record: row.record.clone(),
                });
            }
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

/// Stage `question`, unless its memory changed, got the end it asks about or was
/// asked about since it was read. An open question
/// from before the memory last changed can no longer be answered, so it is
/// withdrawn first; the worker would not come back to ask in its place.
fn stage_question(
    txn: &mut TxnBuilder,
    scope_id: &ScopeId,
    run: &CurationRun,
    question: &Question,
    now: i64,
) {
    txn.push(Statement::with_params(
        "UPDATE review_item SET state = 'withdrawn', resolved_at = ?4
         WHERE scope_id = ?1 AND state = 'open' AND kind = ?2 AND subject = ?3
           AND EXISTS (SELECT 1 FROM memory m WHERE m.scope_id = ?1 AND m.id = ?3
               AND m.updated >= review_item.created)
           AND EXISTS (SELECT 1 FROM curation_run
               WHERE scope_id = ?1 AND run_id = ?5 AND state = 'running')",
        vec![
            Value::from(scope_id),
            Value::from(question.kind.label()),
            Value::from(question.id.as_str()),
            Value::Integer(now),
            Value::from(run.id.as_str()),
        ],
    ));
    txn.push(Statement::with_params(
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         SELECT ?2, ?1, ?3, m.id, ?4, 'open' FROM memory m
         WHERE m.scope_id = ?1 AND m.id = ?5 AND m.status = 'active' AND m.record = ?6
           AND (?3 <> 'stated_end' OR m.valid_until IS NULL) AND m.updated < ?4
           AND EXISTS (SELECT 1 FROM curation_run
               WHERE scope_id = ?1 AND run_id = ?7 AND state = 'running')
         ON CONFLICT DO NOTHING",
        vec![
            Value::from(scope_id),
            Value::from(format!("rvw-{}", Uuid::now_v7().simple())),
            Value::from(question.kind.label()),
            Value::Integer(now),
            Value::from(question.id.as_str()),
            Value::from(question.record.as_str()),
            Value::from(run.id.as_str()),
        ],
    ));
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

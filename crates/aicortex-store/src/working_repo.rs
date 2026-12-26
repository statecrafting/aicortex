//! Working notes (spec 035 B-5, B-6, D-10): what agents tell each other while
//! they share one piece of work, for a day at the most.
//!
//! A note has a table of its own and never a row in `memory`. Recall, the
//! indexes, the embedding queue, curation and export read that table, so none
//! of them can meet a note, whatever a query forgets to say.
//!
//! A note is a memory record the gate has admitted, so what the gate refuses in
//! a memory it refuses here.

use aicortex_gate::Admitted;
use aicortex_types::{Memory, MemoryId, Scope, ScopeKind, Status, TrustClass};
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::ScopeId;

/// The schema version of `working_memory`.
pub const VERSION: u32 = crate::migrations::SOURCE_ACTOR_VERSION + 1;

/// How long a note lives when its writer does not say, in seconds (B-5).
pub const DEFAULT_SECS: u32 = 3_600;

/// The longest a note lives, in seconds (B-5).
pub const MAX_SECS: u32 = 86_400;

/// How many live notes a scope holds at once (B-8).
pub const MAX_NOTES: u32 = 200;

/// How many expired notes one pass removes.
pub const PURGE_ROWS: u32 = 500;

/// Create `working_memory`.
///
/// Not declared additive (spec 046 B-2): an older binary would neither expire
/// the notes nor erase them.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex working notes",
        "CREATE TABLE working_memory (
            scope_id TEXT NOT NULL,
            note_id TEXT NOT NULL,
            document TEXT NOT NULL,
            posted INTEGER NOT NULL,
            expires INTEGER NOT NULL CHECK (expires > posted),
            PRIMARY KEY (scope_id, note_id)
        );
        CREATE INDEX working_memory_expires ON working_memory (expires);",
    )
}

/// One live note.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// The record, as the gate admitted it.
    pub memory: Memory,
    /// The first second it is gone.
    pub expires: UnixSeconds,
}

#[derive(Deserialize)]
struct Row {
    document: String,
    expires: i64,
}

const POST_SQL: &str = "INSERT INTO working_memory (scope_id, note_id, document, posted, expires)
    SELECT ?1, ?2, ?3, ?4, ?5
    WHERE (SELECT COUNT(*) FROM working_memory WHERE scope_id = ?1 AND expires > ?4) < ?6";

/// The repository of working notes.
#[derive(Clone, Copy, Debug, Default)]
pub struct WorkingRepo;

impl WorkingRepo {
    /// Commit `txn` with the note, which lives for `secs` from `now`. `false`
    /// when the scope already holds [`MAX_NOTES`]; the rest of `txn` is
    /// committed all the same.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a working one, a record
    /// that is not a plain assertion, or a life out of bounds; the store's
    /// error, with nothing committed.
    pub async fn post(
        store: &StoreHandle,
        mut txn: TxnBuilder,
        admitted: &Admitted,
        secs: u32,
        now: UnixSeconds,
    ) -> Result<bool, Error> {
        let memory = admitted.memory();
        if !matches!(memory.scope.kind, ScopeKind::Working { .. }) {
            return Err(Error::Validation(
                "a working note lives in a working scope".to_owned(),
            ));
        }
        if memory.status != Status::Active || memory.trust != TrustClass::Assertion {
            return Err(Error::Validation(
                "a working note is an assertion the gate admitted without reserve".to_owned(),
            ));
        }
        if !(1..=MAX_SECS).contains(&secs) {
            return Err(Error::Validation(format!(
                "a working note lives for 1 to {MAX_SECS} seconds"
            )));
        }
        let document = serde_json::to_string(memory)
            .map_err(|error| Error::Validation(format!("a note does not serialize: {error}")))?;
        let at = seconds(now)?;
        txn.push(Statement::with_params(
            POST_SQL,
            vec![
                Value::from(&ScopeId::of(&memory.scope)),
                Value::from(memory.id.to_string()),
                Value::from(document),
                Value::Integer(at),
                Value::Integer(at.saturating_add(i64::from(secs))),
                Value::from(MAX_NOTES),
            ],
        ));
        let results = store.txn(txn.into_statements()).await?;
        Ok(results
            .last()
            .is_some_and(|result| result.rows_affected == 1))
    }

    /// The notes of `scope` that live at `now`, newest first.
    ///
    /// # Errors
    ///
    /// The store's error; [`Error::Integrity`] for a row that does not read.
    pub async fn live(
        store: &StoreHandle,
        scope: &Scope,
        now: UnixSeconds,
    ) -> Result<Vec<Note>, Error> {
        let rows: Vec<Row> = store
            .query_consistent(
                "SELECT document, expires FROM working_memory
                 WHERE scope_id = ?1 AND expires > ?2
                 ORDER BY posted DESC, note_id DESC LIMIT ?3",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::Integer(seconds(now)?),
                    Value::from(MAX_NOTES),
                ],
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                let broken = || Error::Integrity("a working note does not read back".to_owned());
                Ok(Note {
                    memory: serde_json::from_str(&row.document).map_err(|_| broken())?,
                    expires: u64::try_from(row.expires)
                        .map(UnixSeconds::new)
                        .map_err(|_| broken())?,
                })
            })
            .collect()
    }

    /// Remove one note before its time. `false` when the scope holds no such
    /// note.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn remove(store: &StoreHandle, scope: &Scope, id: MemoryId) -> Result<bool, Error> {
        let results = store
            .txn(vec![Statement::with_params(
                "DELETE FROM working_memory WHERE scope_id = ?1 AND note_id = ?2",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(id.to_string()),
                ],
            )])
            .await?;
        Ok(results
            .first()
            .is_some_and(|result| result.rows_affected == 1))
    }

    /// Remove up to [`PURGE_ROWS`] notes of any scope that expired by `now`, and
    /// say how many went. A read never shows one; this is what makes it gone.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn purge(store: &StoreHandle, now: UnixSeconds) -> Result<u64, Error> {
        let results = store
            .txn(vec![Statement::with_params(
                "DELETE FROM working_memory WHERE (scope_id, note_id) IN (
                     SELECT scope_id, note_id FROM working_memory WHERE expires <= ?1
                     ORDER BY expires LIMIT ?2)",
                vec![Value::Integer(seconds(now)?), Value::from(PURGE_ROWS)],
            )])
            .await?;
        Ok(results.first().map_or(0, |result| result.rows_affected))
    }
}

/// Remove a scope's notes (scope erasure, 014 B-9).
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    txn.push(Statement::with_params(
        "DELETE FROM working_memory WHERE scope_id = ?1",
        vec![Value::from(scope_id)],
    ));
}

fn seconds(at: UnixSeconds) -> Result<i64, Error> {
    i64::try_from(at.get())
        .map_err(|_| Error::Validation("a time is beyond what the store holds".to_owned()))
}

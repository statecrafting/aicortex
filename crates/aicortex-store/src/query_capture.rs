//! Queries a scope's owner lets the instance keep, to measure recall with
//! (spec 040 B-11, D-28; 041 B-11).
//!
//! A scope keeps none until its owner turns capture on. A row holds the query
//! after [`crate::query_scrub`], the filter, the time, and the id, rank and
//! score of each result, never a memory's text. A query in which the write
//! gate's detectors find a credential is not kept at all. Rows are removed when
//! their window ends, when the owner asks, and with their scope. Erasing a
//! memory removes it from the results of every row.
//!
//! Nothing here sends a row anywhere.

use std::collections::BTreeMap;

use aicortex_gate::{RuleSet, normalize, secrets};
use aicortex_types::{MemoryId, Scope, ScopeKind};
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::query_scrub::{ScrubPattern, scrub};
use crate::{ReadStore, ScopeId};

/// The schema version of the capture tables.
pub const VERSION: u32 = crate::working_repo::VERSION + 1;

/// How long a row is kept when the owner names no window, in days (B-11).
pub const DEFAULT_RETENTION_DAYS: u32 = 30;

/// The longest window, in days.
pub const MAX_RETENTION_DAYS: u32 = 366;

/// The most rows a scope keeps. The oldest beyond it go when one is added.
pub const MAX_ROWS: u32 = 10_000;

/// The most rows one read returns.
pub const MAX_PAGE: u32 = 500;

/// How many expired rows one pass removes.
pub const PURGE_ROWS: u32 = 500;

/// Create the setting and the rows.
///
/// Not declared additive (spec 046 B-2): an older binary would erase a scope
/// and leave its captured queries, and would not remove them in time.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex captured queries",
        "CREATE TABLE query_capture_setting (
            scope_id TEXT PRIMARY KEY,
            enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
            retention_days INTEGER NOT NULL CHECK (retention_days > 0),
            updated_by TEXT NOT NULL,
            updated INTEGER NOT NULL
        );
        CREATE TABLE query_capture (
            scope_id TEXT NOT NULL,
            capture_id TEXT NOT NULL,
            query TEXT NOT NULL,
            filter TEXT NOT NULL,
            captured INTEGER NOT NULL,
            expires INTEGER NOT NULL CHECK (expires > captured),
            PRIMARY KEY (scope_id, capture_id)
        );
        CREATE INDEX query_capture_order ON query_capture (scope_id, captured, capture_id);
        CREATE INDEX query_capture_expires ON query_capture (expires);
        CREATE TABLE query_capture_result (
            scope_id TEXT NOT NULL,
            capture_id TEXT NOT NULL,
            memory_id TEXT NOT NULL,
            rank INTEGER NOT NULL,
            score REAL NOT NULL,
            PRIMARY KEY (scope_id, capture_id, memory_id)
        );
        CREATE INDEX query_capture_result_memory
            ON query_capture_result (scope_id, memory_id);",
    )
}

/// What a scope's owner decided about capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CaptureSetting {
    /// Whether queries of the scope are kept.
    pub enabled: bool,
    /// For how many days.
    pub retention_days: u32,
}

impl Default for CaptureSetting {
    fn default() -> Self {
        Self {
            enabled: false,
            retention_days: DEFAULT_RETENTION_DAYS,
        }
    }
}

/// One result of a captured query.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapturedResult {
    /// The memory.
    pub memory_id: MemoryId,
    /// Its place, from 1.
    pub rank: u32,
    /// Its fused score.
    pub score: f64,
}

/// Whether a scope keeps its queries, and how many it holds (041 B-11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureState {
    /// The scope's stored id.
    pub scope_id: String,
    /// The scope's kind and key, once something was written to it.
    pub named: Option<(String, String)>,
    /// Whether queries of the scope are kept.
    pub enabled: bool,
    /// How many are held.
    pub held: u64,
}

#[derive(Deserialize)]
struct StateRow {
    scope_id: String,
    kind: Option<String>,
    key: Option<String>,
    enabled: i64,
    held: u64,
}

impl From<StateRow> for CaptureState {
    fn from(row: StateRow) -> Self {
        Self {
            scope_id: row.scope_id,
            named: row.kind.zip(row.key),
            enabled: row.enabled != 0,
            held: row.held,
        }
    }
}

/// The scopes that `?1` owns, those alone. A scope that nothing was written to
/// has no row that says who owns it; only an owner decides on capture, so a
/// setting that `?1` made speaks for it. Where there is a row, that decides,
/// whoever made the setting. No query of a working scope is kept.
const STATES_OF_OWNER_SQL: &str = "WITH mine AS (
        SELECT scope_id FROM scope WHERE owner = ?1 AND kind <> 'working'
        UNION SELECT p.scope_id FROM query_capture_setting p WHERE p.updated_by = ?1
            AND NOT EXISTS (SELECT 1 FROM scope o WHERE o.scope_id = p.scope_id))
    SELECT mine.scope_id AS scope_id, s.kind AS kind, s.key AS key,
        COALESCE(q.enabled, 0) AS enabled,
        (SELECT COUNT(*) FROM query_capture c
            WHERE c.scope_id = mine.scope_id AND c.expires > ?2) AS held
    FROM mine
    LEFT JOIN scope s ON s.scope_id = mine.scope_id AND s.owner = ?1
    LEFT JOIN query_capture_setting q ON q.scope_id = mine.scope_id
    ORDER BY mine.scope_id LIMIT ?3";

/// The scopes whose owner decided on capture, after the id `?1`. Every other
/// scope keeps no query.
const STATES_AFTER_SQL: &str = "SELECT q.scope_id AS scope_id, NULL AS kind, NULL AS key,
        q.enabled AS enabled,
        (SELECT COUNT(*) FROM query_capture c
            WHERE c.scope_id = q.scope_id AND c.expires > ?2) AS held
    FROM query_capture_setting q WHERE q.scope_id > ?1 ORDER BY q.scope_id LIMIT ?3";

/// What became of a query that was offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// It is kept.
    Kept,
    /// The scope keeps none.
    Off,
    /// It holds a credential, so nothing of it is kept.
    Credential,
}

/// One captured query.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CapturedQuery {
    /// Its id.
    pub id: String,
    /// The query, scrubbed.
    pub query: String,
    /// The filter it carried, scrubbed too.
    pub filter: serde_json::Value,
    /// What recall returned, best first.
    pub results: Vec<CapturedResult>,
    /// When it was captured.
    pub captured: UnixSeconds,
    /// The first second it is gone.
    pub expires: UnixSeconds,
}

#[derive(Deserialize)]
struct SettingRow {
    enabled: i64,
    retention_days: u32,
}

#[derive(Deserialize)]
struct Row {
    capture_id: String,
    query: String,
    filter: String,
    captured: i64,
    expires: i64,
}

#[derive(Deserialize)]
struct ResultRow {
    capture_id: String,
    memory_id: String,
    rank: u32,
    score: f64,
}

impl Row {
    fn decode(self, results: Vec<CapturedResult>) -> Result<CapturedQuery, Error> {
        let broken = || Error::Integrity("a captured query does not read back".to_owned());
        let time = |at: i64| {
            u64::try_from(at)
                .map(UnixSeconds::new)
                .map_err(|_| broken())
        };
        Ok(CapturedQuery {
            filter: serde_json::from_str(&self.filter).map_err(|_| broken())?,
            results,
            captured: time(self.captured)?,
            expires: time(self.expires)?,
            id: self.capture_id,
            query: self.query,
        })
    }
}

/// The one member of a search's filter that holds ids by contract (018).
/// A UUID anywhere else is text like any other.
const ID_MEMBER: &str = "entities";

const SETTING_SQL: &str = "SELECT enabled, retention_days FROM query_capture_setting
    WHERE scope_id = ?1";

/// The setting is read again where the row is written, so a query that was
/// running when the owner turned capture off, or erased the scope, leaves none.
const CAPTURE_SQL: &str = "INSERT INTO query_capture
        (scope_id, capture_id, query, filter, captured, expires)
    SELECT ?1, ?2, ?3, ?4, ?5, ?5 + retention_days * 86400
    FROM query_capture_setting WHERE scope_id = ?1 AND enabled = 1";

/// A result is kept beside its row, and only while its memory exists: one that
/// was erased while the search ran is left out.
const RESULT_SQL: &str = "INSERT INTO query_capture_result
        (scope_id, capture_id, memory_id, rank, score)
    SELECT ?1, ?2, ?3, ?4, ?5
    WHERE EXISTS (SELECT 1 FROM query_capture WHERE scope_id = ?1 AND capture_id = ?2)
      AND EXISTS (SELECT 1 FROM memory WHERE scope_id = ?1 AND id = ?3 AND status <> 'erased')";

/// The repository of captured queries.
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryCaptureRepo;

impl QueryCaptureRepo {
    /// Replace the scope's setting. The caller has established that `by` owns
    /// the scope.
    ///
    /// A shorter window also ends the rows already kept sooner; a longer one
    /// prolongs none of them. Turning capture off removes nothing: that is
    /// [`Self::clear`].
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a working scope, which no search reads, or a
    /// window of no days or above [`MAX_RETENTION_DAYS`]; the store's error.
    pub async fn configure(
        store: &StoreHandle,
        scope: &Scope,
        setting: CaptureSetting,
        by: &Sub,
        now: UnixSeconds,
    ) -> Result<(), Error> {
        if matches!(scope.kind, ScopeKind::Working { .. }) {
            return Err(Error::Validation(
                "a working scope is not searched, so it has no queries to capture".to_owned(),
            ));
        }
        if !(1..=MAX_RETENTION_DAYS).contains(&setting.retention_days) {
            return Err(Error::Validation(format!(
                "captured queries are kept for 1 to {MAX_RETENTION_DAYS} days"
            )));
        }
        let scope = ScopeId::of(scope);
        store
            .txn(vec![
                Statement::with_params(
                    "INSERT INTO query_capture_setting
                         (scope_id, enabled, retention_days, updated_by, updated)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (scope_id) DO UPDATE SET enabled = excluded.enabled,
                         retention_days = excluded.retention_days,
                         updated_by = excluded.updated_by, updated = excluded.updated",
                    vec![
                        Value::from(&scope),
                        Value::from(i64::from(setting.enabled)),
                        Value::from(setting.retention_days),
                        Value::from(by.as_str()),
                        Value::Integer(seconds(now)?),
                    ],
                ),
                Statement::with_params(
                    "UPDATE query_capture SET expires = captured + ?2 * 86400
                     WHERE scope_id = ?1 AND expires > captured + ?2 * 86400",
                    vec![Value::from(&scope), Value::from(setting.retention_days)],
                ),
            ])
            .await?;
        Ok(())
    }

    /// The scope's setting; off when nobody decided.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn setting(store: &StoreHandle, scope: &Scope) -> Result<CaptureSetting, Error> {
        let rows: Vec<SettingRow> = store
            .query_consistent(SETTING_SQL, vec![Value::from(&ScopeId::of(scope))])
            .await?;
        Ok(rows
            .into_iter()
            .next()
            .map_or_else(CaptureSetting::default, |row| CaptureSetting {
                enabled: row.enabled == 1,
                retention_days: row.retention_days,
            }))
    }

    /// Whether the scope keeps queries, as this node knows it. Every search
    /// asks, so it reads the local replica (012 B-5); [`Self::capture`] decides.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn seems_enabled(store: &StoreHandle, scope: &Scope) -> Result<bool, Error> {
        let rows: Vec<SettingRow> = store
            .query(SETTING_SQL, vec![Value::from(&ScopeId::of(scope))])
            .await?;
        Ok(rows.first().is_some_and(|row| row.enabled == 1))
    }

    /// Keep `query`, scrubbed, when the scope's owner turned capture on.
    ///
    /// The detectors read the text as the write gate does, normalized (013
    /// B-8), and before anything is scrubbed, so a scrubbed stretch cannot
    /// split a credential and hide it.
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] when no entropy is available; [`Error::Validation`]
    /// when a part does not serialize; the store's error.
    pub async fn capture(
        store: &StoreHandle,
        scope: &Scope,
        query: &str,
        filter: &impl Serialize,
        results: &[CapturedResult],
        added: &[ScrubPattern],
        now: UnixSeconds,
    ) -> Result<Capture, Error> {
        let unwritable =
            |error: serde_json::Error| Error::Validation(format!("a query's parts: {error}"));
        let mut filter = serde_json::to_value(filter).map_err(unwritable)?;
        let Some(query) = checked(query).map(|query| scrub(&query, added)) else {
            return Ok(Capture::Credential);
        };
        if !clean(&mut filter, added, false) {
            return Ok(Capture::Credential);
        }
        let mut id = [0_u8; 16];
        SystemRandom::new()
            .fill(&mut id)
            .map_err(|_| Error::Integrity("no entropy for a capture id".to_owned()))?;
        let id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let scope = ScopeId::of(scope);
        let mut statements = vec![Statement::with_params(
            CAPTURE_SQL,
            vec![
                Value::from(&scope),
                Value::from(id.as_str()),
                Value::from(query),
                Value::from(filter.to_string()),
                Value::Integer(seconds(now)?),
            ],
        )];
        statements.extend(results.iter().map(|result| {
            Statement::with_params(
                RESULT_SQL,
                vec![
                    Value::from(&scope),
                    Value::from(id.as_str()),
                    Value::from(result.memory_id.to_string()),
                    Value::from(result.rank),
                    Value::Real(result.score),
                ],
            )
        }));
        // The new row is never the one that goes, also when a clock went back.
        statements.extend(removal(
            "scope_id = ?1 AND capture_id IN (
                 SELECT capture_id FROM query_capture WHERE scope_id = ?1
                 ORDER BY capture_id = ?3 DESC, captured DESC, capture_id DESC
                 LIMIT -1 OFFSET ?2)",
            &[
                Value::from(&scope),
                Value::from(MAX_ROWS),
                Value::from(id.as_str()),
            ],
        ));
        let kept = store
            .txn(statements)
            .await?
            .first()
            .is_some_and(|result| result.rows_affected == 1);
        Ok(if kept { Capture::Kept } else { Capture::Off })
    }

    /// The scope's rows that live at `now`, oldest first, after `after`, at
    /// most `limit` (capped at [`MAX_PAGE`]).
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] for a row that does not read back; the store's
    /// error.
    pub async fn page(
        store: &StoreHandle,
        scope: &Scope,
        after: Option<&CapturedQuery>,
        limit: u32,
        now: UnixSeconds,
    ) -> Result<Vec<CapturedQuery>, Error> {
        let (at, id) = match after {
            Some(row) => (seconds(row.captured)?, row.id.as_str()),
            None => (-1, ""),
        };
        let rows: Vec<Row> = store
            .query_consistent(
                "SELECT capture_id, query, filter, captured, expires FROM query_capture
                 WHERE scope_id = ?1 AND expires > ?2 AND (captured, capture_id) > (?3, ?4)
                 ORDER BY captured, capture_id LIMIT ?5",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::Integer(seconds(now)?),
                    Value::Integer(at),
                    Value::from(id),
                    Value::from(limit.clamp(1, MAX_PAGE)),
                ],
            )
            .await?;
        let ids: Vec<&str> = rows.iter().map(|row| row.capture_id.as_str()).collect();
        let ids = serde_json::to_string(&ids)
            .map_err(|_| Error::Integrity("capture ids do not serialize".to_owned()))?;
        let found: Vec<ResultRow> = store
            .query_consistent(
                "SELECT capture_id, memory_id, rank, score FROM query_capture_result
                 WHERE scope_id = ?1 AND capture_id IN (SELECT value FROM json_each(?2))
                 ORDER BY capture_id, rank",
                vec![Value::from(&ScopeId::of(scope)), Value::from(ids)],
            )
            .await?;
        let mut results: BTreeMap<String, Vec<CapturedResult>> = BTreeMap::new();
        for row in found {
            let memory_id = MemoryId::parse(&row.memory_id)
                .map_err(|_| Error::Integrity("a captured result names no memory".to_owned()))?;
            results
                .entry(row.capture_id)
                .or_default()
                .push(CapturedResult {
                    memory_id,
                    rank: row.rank,
                    score: row.score,
                });
        }
        rows.into_iter()
            .map(|row| {
                let results = results.remove(&row.capture_id).unwrap_or_default();
                row.decode(results)
            })
            .collect()
    }

    /// How many rows of the scope live at `now`.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn count(store: &StoreHandle, scope: &Scope, now: UnixSeconds) -> Result<u64, Error> {
        #[derive(Deserialize)]
        struct Count {
            count: u64,
        }
        let rows: Vec<Count> = store
            .query_consistent(
                "SELECT COUNT(*) AS count FROM query_capture WHERE scope_id = ?1 AND expires > ?2",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::Integer(seconds(now)?),
                ],
            )
            .await?;
        Ok(rows.first().map_or(0, |row| row.count))
    }

    /// The state of every scope that `owner` owns, by scope id, at most `limit`.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn states_of_owner(
        store: &StoreHandle,
        owner: &Sub,
        now: UnixSeconds,
        limit: u32,
    ) -> Result<Vec<CaptureState>, Error> {
        let values = vec![
            Value::from(owner.as_str()),
            Value::Integer(seconds(now)?),
            Value::from(limit),
        ];
        let rows: Vec<StateRow> = store.query_consistent(STATES_OF_OWNER_SQL, values).await?;
        Ok(rows.into_iter().map(CaptureState::from).collect())
    }

    /// The state of the scopes with an id after `after` whose owner decided on
    /// capture, at most `limit`, for a report on the whole deployment.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn states_after(
        store: &impl ReadStore,
        after: &str,
        now: UnixSeconds,
        limit: u32,
    ) -> Result<Vec<CaptureState>, Error> {
        let values = vec![
            Value::from(after),
            Value::Integer(seconds(now)?),
            Value::from(limit),
        ];
        let rows: Vec<StateRow> = store.query(STATES_AFTER_SQL, values).await?;
        Ok(rows.into_iter().map(CaptureState::from).collect())
    }

    /// Remove every row of the scope and say how many went (041 B-11). The
    /// setting stays.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn clear(store: &StoreHandle, scope: &Scope) -> Result<u64, Error> {
        let results = store
            .txn(removal("scope_id = ?1", &[Value::from(&ScopeId::of(scope))]).into())
            .await?;
        Ok(results.last().map_or(0, |result| result.rows_affected))
    }

    /// Remove up to [`PURGE_ROWS`] rows of any scope whose window ended by
    /// `now`, and say how many went. A read never shows one; this is what makes
    /// it gone.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn purge(store: &StoreHandle, now: UnixSeconds) -> Result<u64, Error> {
        let results = store
            .txn(
                removal(
                    "(scope_id, capture_id) IN (
                         SELECT scope_id, capture_id FROM query_capture WHERE expires <= ?1
                         ORDER BY expires, scope_id, capture_id LIMIT ?2)",
                    &[Value::Integer(seconds(now)?), Value::from(PURGE_ROWS)],
                )
                .into(),
            )
            .await?;
        Ok(results.last().map_or(0, |result| result.rows_affected))
    }
}

/// Remove the rows that `which` selects, their results first, because `which`
/// may read the rows.
fn removal(which: &str, with: &[Value]) -> [Statement; 2] {
    ["query_capture_result", "query_capture"].map(|table| {
        Statement::with_params(format!("DELETE FROM {table} WHERE {which}"), with.to_vec())
    })
}

/// Remove a scope's captured queries and its setting (scope erasure, 014 B-9).
/// Without the setting, capture is off again.
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    for statement in removal("scope_id = ?1", &[Value::from(scope_id)]) {
        txn.push(statement);
    }
    txn.push(Statement::with_params(
        "DELETE FROM query_capture_setting WHERE scope_id = ?1",
        vec![Value::from(scope_id)],
    ));
}

/// `text` as the write gate reads it, or nothing when it holds a credential.
fn checked(text: &str) -> Option<String> {
    let text = normalize::text(text);
    secrets::scan(&text, &RuleSet::standard().secrets)
        .is_none()
        .then_some(text)
}

/// Scrub every text of a filter in place. `false` when one holds a credential.
///
/// `ids` says that the value belongs to [`ID_MEMBER`]. A UUID there is checked
/// like the rest and not scrubbed: its digits are no telephone number, and
/// without it the filter could not be used again.
fn clean(value: &mut serde_json::Value, added: &[ScrubPattern], ids: bool) -> bool {
    match value {
        serde_json::Value::String(text) => {
            let Some(checked) = checked(text) else {
                return false;
            };
            let id = ids && checked.len() == 36 && uuid::Uuid::try_parse(&checked).is_ok();
            *text = if id { checked } else { scrub(&checked, added) };
            true
        }
        serde_json::Value::Array(values) => values.iter_mut().all(|value| clean(value, added, ids)),
        serde_json::Value::Object(fields) => fields
            .iter_mut()
            .all(|(name, value)| clean(value, added, name == ID_MEMBER)),
        _ => true,
    }
}

fn seconds(at: UnixSeconds) -> Result<i64, Error> {
    i64::try_from(at.get())
        .map_err(|_| Error::Validation("a time is beyond what the store holds".to_owned()))
}

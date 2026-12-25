//! What an import of a portable archive remembers (spec 042 B-4, B-5, D-17 to
//! D-21).
//!
//! The tables live here for the reason 030's do: the migration list and
//! erasure are this crate's. `aicortex-ingest` owns when a row is written.
//!
//! - `import_run`: one import of one archive into one scope, and how far it
//!   got. The archive is named by its content digest, for which alone a
//!   position holds.
//! - `import_map`: which local row an original id became, for any kind of
//!   record. The ids of memories are UUIDs. Those of the graph can be any text,
//!   and the importer writes a digest of one that is not in the store's own
//!   form.
//! - `import_note`: what an import has to report, by original id, or by the
//!   place of the record (`part:line`) when it has no id that can be shown.
//! - `import_erased`: markers of original ids whose local row was erased. An
//!   erasure removes the mapping and leaves the marker, a digest nobody can
//!   read an id out of, so that a later import does not bring the memory back
//!   (D-19). When the erasure cascaded, the marker names its Decision, so that
//!   an import can refuse what was derived from the memory (D-36).
//!
//! No row holds memory content. The original actor, trust, and provenance are
//! in `memory_source.claimed`, on the row of the capture they belong to, which
//! erasure already removes.

use std::collections::{BTreeMap, BTreeSet};

use aicortex_types::{MemoryId, Scope};
use rahi_store::{Blob, Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::{Deserialize, Serialize};

use crate::hex_digest;
use crate::scope_repo::{ScopeId, seconds_to_sql};

/// The schema version of the import tables.
pub const VERSION: u32 = crate::embedding_spend_table::VERSION + 1;

/// The `kind` of a mapped memory, as the archive names it.
pub const KIND_MEMORY: &str = "memories";

/// The longest supersession chain a link is checked against.
const MAX_CHAIN: i64 = 10_000;

/// The most rows [`ImportRepo::noted`] returns.
pub const MAX_NOTED_ROWS: u32 = 500;

/// Create the import tables and the claimed origin of a capture.
///
/// Not declared additive (spec 046 B-2): an older binary would not remove the
/// mapping when it erases a memory or a scope, nor leave the marker that keeps
/// an import from bringing it back.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex archive imports",
        "CREATE TABLE import_run (
            scope_id TEXT NOT NULL,
            archive TEXT NOT NULL,
            started_by TEXT NOT NULL,
            started INTEGER NOT NULL,
            touched INTEGER NOT NULL,
            finished INTEGER,
            phase INTEGER NOT NULL,
            part INTEGER NOT NULL,
            line INTEGER NOT NULL,
            PRIMARY KEY (scope_id, archive)
        );
        CREATE TABLE import_map (
            scope_id TEXT NOT NULL,
            archive TEXT NOT NULL,
            kind TEXT NOT NULL,
            original_id TEXT NOT NULL,
            local_id TEXT NOT NULL,
            created INTEGER NOT NULL CHECK (created IN (0, 1)),
            awaits TEXT,
            marker TEXT NOT NULL,
            PRIMARY KEY (scope_id, archive, kind, original_id)
        );
        CREATE INDEX import_map_local ON import_map (scope_id, kind, local_id);
        CREATE INDEX import_map_marker ON import_map (scope_id, marker);
        CREATE INDEX import_map_awaits ON import_map (scope_id, archive, kind, original_id)
            WHERE awaits IS NOT NULL;
        CREATE TABLE import_note (
            scope_id TEXT NOT NULL,
            archive TEXT NOT NULL,
            kind TEXT NOT NULL,
            record TEXT NOT NULL,
            note TEXT NOT NULL,
            count INTEGER NOT NULL,
            PRIMARY KEY (scope_id, archive, kind, record, note)
        );
        CREATE TABLE import_erased (
            scope_id TEXT NOT NULL,
            marker TEXT NOT NULL,
            PRIMARY KEY (scope_id, marker)
        );
        ALTER TABLE memory_source ADD COLUMN claimed TEXT",
    )
}

/// The schema version of `import_erased.cascaded_by`.
pub const CASCADED_VERSION: u32 = crate::graph_tables::DROPPED_MENTIONS_VERSION + 1;

/// Let a marker name the cascading erasure that left it (D-36). A marker from
/// before holds no id its receipt could be found by, so it stays without one.
#[must_use]
pub fn cascaded_migration() -> Migration {
    Migration::new(
        CASCADED_VERSION,
        "aicortex markers of cascading erasures",
        "ALTER TABLE import_erased ADD COLUMN cascaded_by TEXT",
    )
    .additive()
}

/// Replace the mapping of `memories`, a batch being erased, by its markers
/// (014 B-7). A fixed number of statements, whatever the batch. `cascade` is
/// the Decision of the erasure when it cascades.
///
/// # Errors
///
/// [`Error::Integrity`] when the ids do not serialize.
pub fn stage_memory_erasure(
    txn: &mut TxnBuilder,
    scope_id: &str,
    memories: &[String],
    cascade: Option<&str>,
) -> Result<(), Error> {
    let ids = list(memories)?;
    txn.push(Statement::with_params(
        "INSERT INTO import_erased (scope_id, marker, cascaded_by)
         SELECT scope_id, marker, ?3 FROM import_map WHERE scope_id = ?1 AND kind = 'memories'
            AND local_id IN (SELECT value FROM json_each(?2))
         ON CONFLICT (scope_id, marker)
            DO UPDATE SET cascaded_by = COALESCE(cascaded_by, excluded.cascaded_by)",
        vec![
            Value::from(scope_id),
            Value::from(ids.clone()),
            Value::from(cascade.map(str::to_owned)),
        ],
    ));
    for sql in [
        "DELETE FROM import_note WHERE scope_id = ?1 AND kind = 'memories'
            AND (archive, record) IN (SELECT archive, original_id FROM import_map
                WHERE scope_id = ?1 AND kind = 'memories'
                  AND local_id IN (SELECT value FROM json_each(?2)))",
        "DELETE FROM import_map WHERE scope_id = ?1 AND kind = 'memories'
            AND local_id IN (SELECT value FROM json_each(?2))",
    ] {
        txn.push(Statement::with_params(
            sql,
            vec![Value::from(scope_id), Value::from(ids.clone())],
        ));
    }
    Ok(())
}

/// The same for a whole scope (014 B-9). Its runs go too, so an import under
/// way stops at its next transaction.
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    for sql in [
        "INSERT OR IGNORE INTO import_erased (scope_id, marker)
         SELECT scope_id, marker FROM import_map WHERE scope_id = ?1 AND kind = 'memories'",
        "DELETE FROM import_map WHERE scope_id = ?1",
        "DELETE FROM import_note WHERE scope_id = ?1",
        "DELETE FROM import_run WHERE scope_id = ?1",
    ] {
        txn.push(Statement::with_params(sql, vec![Value::from(scope_id)]));
    }
}

/// How far an import got: a phase, and in it a file and a line of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ImportPosition {
    /// The phase, which the importer numbers.
    pub phase: u32,
    /// The file's number.
    pub part: u32,
    /// The lines of it that are done.
    pub line: u32,
}

/// What an original id became.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapped {
    /// The local memory.
    pub local: MemoryId,
    /// Whether the import stored it, rather than finding it here.
    pub created: bool,
}

/// What an original id of the graph became (D-34).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct MappedGraph {
    /// The local row.
    pub local: String,
    /// Whether the import made the row, rather than finding it here.
    #[serde(deserialize_with = "flag")]
    pub created: bool,
    /// For an entity: the original id of the one it waits to be merged into.
    pub awaits: Option<String>,
}

fn flag<'de, D: serde::Deserializer<'de>>(from: D) -> Result<bool, D::Error> {
    Ok(i64::deserialize(from)? != 0)
}

/// Where a memory of the archive says something (D-34).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Surface {
    /// The local memory.
    pub local: String,
    /// The bytes of its text in the range asked for, as far as it has them.
    pub said: Blob,
}

/// What the store knows of an original id before its record is imported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// This import has already dealt with the id.
    pub before: bool,
    /// The memory it names, or became, was erased from this scope.
    pub erased_here: bool,
}

/// One line of a report.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct NotedRecord {
    /// The kind of record, by the archive's name for it.
    pub kind: String,
    /// The original id, or `part:line`.
    pub record: String,
    /// How often it was noted.
    pub count: u64,
}

/// The totals of an import, from the store.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportTotals {
    /// Memories stored under a new id.
    pub stored: u64,
    /// Memories whose content was already here.
    pub merged: u64,
    /// Per note, how many records carry it and how often in all.
    pub notes: BTreeMap<String, (u64, u64)>,
}

/// One capture of the archive beyond a memory's first.
#[derive(Clone, Copy, Debug)]
pub struct ClaimedCapture<'a> {
    /// The local memory.
    pub local: MemoryId,
    /// The source system the import stores under.
    pub system: &'a str,
    /// Who made this capture: the import, as JSON (014 D-32).
    pub actor: &'a str,
    /// The original id of the memory.
    pub original: &'a str,
    /// When it was said, and when it was stored, held to the present.
    pub times: (UnixSeconds, UnixSeconds),
    /// What the archive says of it, as JSON.
    pub claimed: &'a str,
}

/// The import tables of one scope and one archive.
#[derive(Clone, Debug)]
pub struct ImportRepo {
    scope: ScopeId,
    archive: String,
}

#[derive(Deserialize)]
struct Ids {
    id: String,
}

#[derive(Deserialize)]
struct MapRow {
    original_id: String,
    local_id: String,
    created: i64,
}

#[derive(Deserialize)]
struct GraphRow {
    original_id: String,
    #[serde(flatten)]
    mapped: MappedGraph,
}

#[derive(Deserialize)]
struct AwaitRow {
    original_id: String,
    local_id: String,
    awaits: String,
}

#[derive(Deserialize)]
struct SeenRow {
    before: i64,
    erased_here: i64,
}

#[derive(Deserialize)]
struct TotalRow {
    note: String,
    records: u64,
    total: u64,
}

fn list<T: Serialize>(ids: &[T]) -> Result<String, Error> {
    serde_json::to_string(ids)
        .map_err(|error| Error::Integrity(format!("a list of ids does not serialize: {error}")))
}

fn local_id(text: &str) -> Result<MemoryId, Error> {
    MemoryId::parse(text)
        .map_err(|_| Error::Integrity("import_map holds a bad local id".to_owned()))
}

/// Whether a memory is still here to be written to.
const LIVE: &str = "EXISTS (SELECT 1 FROM memory
    WHERE scope_id = ?1 AND id = ?2 AND status <> 'erased')";

impl ImportRepo {
    /// The tables as the import of `archive`, a content digest, sees them.
    #[must_use]
    pub fn new(scope: &Scope, archive: &str) -> Self {
        Self {
            scope: ScopeId::of(scope),
            archive: archive.to_owned(),
        }
    }

    /// The marker of an original memory id in this scope. The same for every
    /// archive, so a newer export of the same source does not undo an erasure.
    #[must_use]
    pub fn marker(&self, original: &str) -> String {
        hex_digest(
            format!(
                "aicortex import\x1f{}\x1f{KIND_MEMORY}\x1f{original}",
                self.scope.as_str()
            )
            .as_bytes(),
        )
    }

    fn params(&self, more: Vec<Value>) -> Vec<Value> {
        let mut params = vec![Value::from(&self.scope), Value::from(self.archive.as_str())];
        params.extend(more);
        params
    }

    /// The position of the import, which is recorded as begun if it was not.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn open(
        &self,
        store: &StoreHandle,
        by: &Sub,
        at: UnixSeconds,
    ) -> Result<ImportPosition, Error> {
        if let Some(position) = self.position(store).await? {
            return Ok(position);
        }
        store
            .txn(vec![Statement::with_params(
                "INSERT OR IGNORE INTO import_run
                    (scope_id, archive, started_by, started, touched, phase, part, line)
                 VALUES (?1, ?2, ?3, ?4, ?4, 0, 0, 0)",
                self.params(vec![
                    Value::from(by.as_str()),
                    Value::Integer(seconds_to_sql(at)),
                ]),
            )])
            .await?;
        self.position(store).await?.ok_or_else(|| {
            Error::Conflict("the scope was erased while an import into it began".to_owned())
        })
    }

    /// The position of the import, if there is one.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn position(&self, store: &StoreHandle) -> Result<Option<ImportPosition>, Error> {
        let rows: Vec<ImportPosition> = store
            .query_consistent(
                "SELECT phase, part, line FROM import_run WHERE scope_id = ?1 AND archive = ?2",
                self.params(vec![]),
            )
            .await?;
        Ok(rows.into_iter().next())
    }

    /// The statement every transaction opens with: it aborts the transaction
    /// unless the import still stands at `at`. Another importer, or an erasure
    /// of the scope, moves or removes the row.
    #[must_use]
    pub fn guard(&self, at: ImportPosition) -> Statement {
        Statement::with_params(
            "INSERT INTO import_run (scope_id, archive, started_by, started, touched, phase,
                part, line)
             SELECT NULL, NULL, '', 0, 0, 0, 0, 0 WHERE NOT EXISTS (
                SELECT 1 FROM import_run WHERE scope_id = ?1 AND archive = ?2
                    AND phase = ?3 AND part = ?4 AND line = ?5)",
            self.params(vec![
                Value::from(at.phase),
                Value::from(at.part),
                Value::from(at.line),
            ]),
        )
    }

    /// Abort the transaction if a memory it stores was erased here since it
    /// was looked up.
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] when the ids do not serialize.
    pub fn guard_erased(&self, originals: &[String]) -> Result<Statement, Error> {
        Ok(Statement::with_params(
            format!(
                "INSERT INTO import_run (scope_id, archive, started_by, started, touched, phase,
                    part, line)
                 SELECT NULL, NULL, '', 0, 0, 0, 0, 0 WHERE {ERASED_HERE}"
            ),
            self.erased_params(originals)?,
        ))
    }

    /// The lists are JSON for `json_each`, so an empty one is `[]` and finds
    /// nothing.
    fn erased_params(&self, originals: &[String]) -> Result<Vec<Value>, Error> {
        let markers: Vec<String> = originals.iter().map(|id| self.marker(id)).collect();
        Ok(vec![
            Value::from(&self.scope),
            Value::from(list(&markers)?),
            Value::from(list(originals)?),
        ])
    }

    /// Move the import to `to`, and end it when `finished`.
    #[must_use]
    pub fn advance(&self, to: ImportPosition, finished: bool, at: UnixSeconds) -> Statement {
        Statement::with_params(
            "UPDATE import_run SET phase = ?3, part = ?4, line = ?5, touched = ?6,
                finished = CASE WHEN ?7 = 1 THEN ?6 END
             WHERE scope_id = ?1 AND archive = ?2",
            self.params(vec![
                Value::from(to.phase),
                Value::from(to.part),
                Value::from(to.line),
                Value::Integer(seconds_to_sql(at)),
                Value::Integer(i64::from(finished)),
            ]),
        )
    }

    /// What is known of an original memory id.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn seen(&self, store: &StoreHandle, original: &str) -> Result<Seen, Error> {
        let mut params = self.erased_params(std::slice::from_ref(&original.to_owned()))?;
        params.extend([Value::from(self.archive.as_str()), Value::from(original)]);
        let rows: Vec<SeenRow> = store
            .query_consistent(
                format!(
                    "SELECT EXISTS (SELECT 1 FROM import_map WHERE scope_id = ?1 AND archive = ?4
                        AND kind = 'memories' AND original_id = ?5)
                    OR EXISTS (SELECT 1 FROM import_note WHERE scope_id = ?1 AND archive = ?4
                        AND kind = 'memories' AND record = ?5) AS before,
                    ({ERASED_HERE}) AS erased_here"
                ),
                params,
            )
            .await?;
        Ok(rows.first().map_or_else(Seen::default, |row| Seen {
            before: row.before == 1,
            erased_here: row.erased_here == 1,
        }))
    }

    /// Which of `originals` this import has dealt with, or were erased here.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn known(
        &self,
        store: &StoreHandle,
        originals: &[String],
    ) -> Result<BTreeSet<String>, Error> {
        let markers: BTreeMap<String, &String> =
            originals.iter().map(|id| (self.marker(id), id)).collect();
        let keys: Vec<String> = markers.keys().cloned().collect();
        let rows: Vec<Ids> = store
            .query_consistent(
                "SELECT original_id AS id FROM import_map WHERE scope_id = ?1 AND archive = ?2
                    AND kind = 'memories' AND original_id IN (SELECT value FROM json_each(?3))
                 UNION SELECT record FROM import_note WHERE scope_id = ?1 AND archive = ?2
                    AND kind = 'memories' AND record IN (SELECT value FROM json_each(?3))
                 UNION SELECT marker FROM import_erased WHERE scope_id = ?1
                    AND marker IN (SELECT value FROM json_each(?4))",
                self.params(vec![
                    Value::from(list(originals)?),
                    Value::from(list(&keys)?),
                ]),
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| match markers.get(&row.id) {
                Some(original) => (*original).clone(),
                None => row.id,
            })
            .collect())
    }

    /// Whether a memory of `originals`, of any number, was erased here.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn any_erased(
        &self,
        store: &StoreHandle,
        originals: &[String],
    ) -> Result<bool, Error> {
        for some in originals.chunks(1000) {
            let rows: Vec<Ids> = store
                .query_consistent(
                    format!("SELECT '' AS id WHERE {ERASED_HERE}"),
                    self.erased_params(some)?,
                )
                .await?;
            if !rows.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The Decision of a cascading erasure that removed a memory of
    /// `originals`, of any number, if there is one: by its marker, or by the
    /// receipt when the archive names it by its id here.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn cascaded_by(
        &self,
        store: &StoreHandle,
        originals: &[String],
    ) -> Result<Option<String>, Error> {
        for some in originals.chunks(1000) {
            let mut params = self.erased_params(some)?;
            params.push(Value::from(crate::KIND_ERASE));
            let rows: Vec<Ids> = store
                .query_consistent(
                    "SELECT cascaded_by AS id FROM import_erased WHERE scope_id = ?1
                        AND marker IN (SELECT value FROM json_each(?2))
                        AND cascaded_by IS NOT NULL
                     UNION SELECT ?4 || '-' || target FROM erasure_receipt WHERE scope_id = ?1
                        AND EXISTS (SELECT 1 FROM memory WHERE scope_id = ?1
                            AND status = 'erased' AND id IN (SELECT value FROM json_each(?3)))
                        AND json_extract(decision, '$.payload.cascade') = 1
                        AND (target IN (SELECT value FROM json_each(?3))
                            OR EXISTS (SELECT 1 FROM json_each(decision, '$.payload.cascaded')
                                WHERE value IN (SELECT value FROM json_each(?3))))
                     ORDER BY id LIMIT 1",
                    params,
                )
                .await?;
            if let Some(row) = rows.into_iter().next() {
                return Ok(Some(row.id));
            }
        }
        Ok(None)
    }

    /// What each of `originals` became. One that is not here has no mapping.
    ///
    /// # Errors
    ///
    /// The store's error; [`Error::Integrity`] for a bad local id.
    pub async fn resolve(
        &self,
        store: &StoreHandle,
        originals: &[String],
    ) -> Result<BTreeMap<String, Mapped>, Error> {
        let rows: Vec<MapRow> = store
            .query_consistent(
                "SELECT original_id, local_id, created FROM import_map
                 WHERE scope_id = ?1 AND archive = ?2 AND kind = 'memories'
                    AND original_id IN (SELECT value FROM json_each(?3))",
                self.params(vec![Value::from(list(originals)?)]),
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                let local = local_id(&row.local_id)?;
                let created = row.created == 1;
                Ok((row.original_id, Mapped { local, created }))
            })
            .collect()
    }

    /// Record what an original memory id became. `awaits` is the original id
    /// of its successor, which may not be imported yet.
    pub fn stage_map(
        &self,
        txn: &mut TxnBuilder,
        original: &str,
        local: MemoryId,
        created: bool,
        awaits: Option<&str>,
    ) {
        txn.push(Statement::with_params(
            "INSERT INTO import_map
                (scope_id, archive, kind, original_id, local_id, created, awaits, marker)
             VALUES (?1, ?2, 'memories', ?3, ?4, ?5, ?6, ?7)",
            self.params(vec![
                Value::from(original),
                Value::from(local.to_string()),
                Value::Integer(i64::from(created)),
                Value::from(awaits.map(str::to_owned)),
                Value::from(self.marker(original)),
            ]),
        ));
    }

    /// Note something about a record, adding to what was noted before.
    pub fn stage_note(&self, txn: &mut TxnBuilder, kind: &str, record: &str, note: &str) {
        txn.push(Statement::with_params(
            "INSERT INTO import_note (scope_id, archive, kind, record, note, count)
             VALUES (?1, ?2, ?3, ?4, ?5, 1)
             ON CONFLICT (scope_id, archive, kind, record, note) DO UPDATE SET count = count + 1",
            self.params(vec![
                Value::from(kind),
                Value::from(record),
                Value::from(note),
            ]),
        ));
    }

    /// Note something about a memory of the archive that this import already
    /// dealt with. Nothing is noted once it was erased here, so its id does
    /// not come back.
    pub fn stage_note_known(&self, txn: &mut TxnBuilder, original: &str, note: &str) {
        txn.push(Statement::with_params(
            "INSERT INTO import_note (scope_id, archive, kind, record, note, count)
             SELECT ?1, ?2, 'memories', ?3, ?4, 1 WHERE EXISTS (
                SELECT 1 FROM import_map WHERE scope_id = ?1 AND archive = ?2
                    AND kind = 'memories' AND original_id = ?3)
                OR EXISTS (SELECT 1 FROM import_note WHERE scope_id = ?1 AND archive = ?2
                    AND kind = 'memories' AND record = ?3)
             ON CONFLICT (scope_id, archive, kind, record, note) DO UPDATE SET count = count + 1",
            self.params(vec![Value::from(original), Value::from(note)]),
        ));
    }

    /// Give a memory this transaction stores the state the archive gives it:
    /// the columns, and `patch` merged into the record. `status` is a move out
    /// of `active`, whose counters the caller moves.
    pub fn stage_state(
        &self,
        txn: &mut TxnBuilder,
        local: MemoryId,
        status: Option<&str>,
        times: (UnixSeconds, Option<UnixSeconds>),
        origin_erased: bool,
        patch: &str,
    ) {
        txn.push(Statement::with_params(
            "UPDATE memory SET status = COALESCE(?3, status), updated = ?4, valid_until = ?5,
                origin_erased = ?6, record = json_patch(record, ?7)
             WHERE scope_id = ?1 AND id = ?2",
            vec![
                Value::from(&self.scope),
                Value::from(local.to_string()),
                Value::from(status.map(str::to_owned)),
                Value::Integer(seconds_to_sql(times.0)),
                Value::from(times.1.map(seconds_to_sql)),
                Value::Integer(i64::from(origin_erased)),
                Value::from(patch),
            ],
        ));
    }

    /// Keep what the archive says of the capture this transaction just staged.
    pub fn stage_claim(&self, txn: &mut TxnBuilder, local: MemoryId, claimed: &str) {
        txn.push(Statement::with_params(
            "UPDATE memory_source SET claimed = ?3 WHERE scope_id = ?1 AND memory_id = ?2
                AND ordinal = (SELECT MAX(ordinal) FROM memory_source
                    WHERE scope_id = ?1 AND memory_id = ?2)",
            vec![
                Value::from(&self.scope),
                Value::from(local.to_string()),
                Value::from(claimed),
            ],
        ));
    }

    /// Whether capture `ordinal` of a memory of the archive is already kept.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn has_capture(
        &self,
        store: &StoreHandle,
        local: MemoryId,
        original: &str,
        ordinal: u32,
    ) -> Result<bool, Error> {
        let rows: Vec<Ids> = store
            .query_consistent(
                "SELECT memory_id AS id FROM memory_source WHERE scope_id = ?1
                    AND source_locator = ?2 AND memory_id = ?3 AND source_external_id = ?4
                    AND json_extract(claimed, '$.ordinal') = ?5
                    AND json_extract(claimed, '$.provenance') IS NOT NULL LIMIT 1",
                self.params(vec![
                    Value::from(local.to_string()),
                    Value::from(original),
                    Value::from(ordinal),
                ]),
            )
            .await?;
        Ok(!rows.is_empty())
    }

    /// Add the archive's provenance to what is kept of a memory's first
    /// capture.
    pub fn stage_first_capture(&self, txn: &mut TxnBuilder, capture: &ClaimedCapture<'_>) {
        txn.push(Statement::with_params(
            "UPDATE memory_source SET claimed = json_set(claimed, '$.provenance', json(?5)),
                captured_at = ?6
             WHERE scope_id = ?1 AND source_locator = ?2 AND memory_id = ?3
                AND source_external_id = ?4 AND json_extract(claimed, '$.ordinal') = 0",
            self.params(vec![
                Value::from(capture.local.to_string()),
                Value::from(capture.original),
                Value::from(capture.claimed),
                Value::Integer(seconds_to_sql(capture.times.0)),
            ]),
        ));
    }

    /// Append a later capture at the memory's next free ordinal.
    pub fn stage_later_capture(&self, txn: &mut TxnBuilder, capture: &ClaimedCapture<'_>) {
        txn.push(Statement::with_params(
            format!(
                "INSERT INTO memory_source (scope_id, memory_id, ordinal, source_system,
                    source_external_id, source_locator, captured_at, ingested_at, claimed, actor)
                 SELECT ?1, ?2, (SELECT COALESCE(MAX(ordinal), -1) + 1 FROM memory_source
                        WHERE scope_id = ?1 AND memory_id = ?2), ?3, ?4, ?5, ?6, ?7, ?8, ?9
                 WHERE {LIVE}"
            ),
            vec![
                Value::from(&self.scope),
                Value::from(capture.local.to_string()),
                Value::from(capture.system),
                Value::from(capture.original),
                Value::from(self.archive.as_str()),
                Value::Integer(seconds_to_sql(capture.times.0)),
                Value::Integer(seconds_to_sql(capture.times.1)),
                Value::from(capture.claimed),
                Value::from(capture.actor),
            ],
        ));
    }

    /// Write the live provenance of a memory the import stored: `patch` merged
    /// into the record, and the columns and derivation rows that project it
    /// (012 D-3). `missing` are the memories it names that did not resolve.
    /// The memory is marked when one of these or of its parents was erased
    /// here (014 B-8), or when the caller found that and says `origin_erased`.
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] when the ids do not serialize.
    pub fn stage_provenance(
        &self,
        txn: &mut TxnBuilder,
        local: MemoryId,
        live: &aicortex_types::Provenance,
        patch: &str,
        missing: &[String],
        origin_erased: bool,
    ) -> Result<(), Error> {
        let parents: Vec<String> = live.derived_from.iter().map(ToString::to_string).collect();
        let ids = |more: Vec<Value>| {
            let mut params = vec![Value::from(&self.scope), Value::from(local.to_string())];
            params.extend(more);
            params
        };
        txn.push(Statement::with_params(
            "UPDATE memory SET record = json_patch(record, ?3)
             WHERE scope_id = ?1 AND id = ?2 AND status <> 'erased'",
            ids(vec![Value::from(patch)]),
        ));
        txn.push(Statement::with_params(
            "UPDATE provenance SET captured_at = ?3, extractor_name = ?4, extractor_version = ?5,
                conversation_id = ?6, conversation_turn = ?7
             WHERE scope_id = ?1 AND memory_id = ?2",
            ids(vec![
                Value::Integer(seconds_to_sql(live.captured_at)),
                Value::from(live.extractor.as_ref().map(|by| by.name.clone())),
                Value::from(live.extractor.as_ref().map(|by| by.version.clone())),
                Value::from(live.conversation.as_ref().map(|at| at.id.to_string())),
                Value::from(live.conversation.as_ref().map(|at| i64::from(at.turn))),
            ]),
        ));
        if !parents.is_empty() {
            txn.push(Statement::with_params(
                format!(
                    "INSERT OR IGNORE INTO memory_derivation
                        (scope_id, memory_id, parent_id, position)
                     SELECT ?1, ?2, value, key FROM json_each(?3) WHERE {LIVE}"
                ),
                ids(vec![Value::from(list(&parents)?)]),
            ));
        }
        let mut erased = missing.to_vec();
        erased.extend(parents);
        if origin_erased || !erased.is_empty() {
            let mut params = self.erased_params(&erased)?;
            params.push(Value::from(local.to_string()));
            params.push(Value::Integer(i64::from(origin_erased)));
            txn.push(Statement::with_params(
                format!(
                    "UPDATE memory SET origin_erased = 1
                     WHERE scope_id = ?1 AND id = ?4 AND status <> 'erased'
                        AND (?5 = 1 OR {ERASED_HERE})"
                ),
                params,
            ));
        }
        Ok(())
    }

    /// The next memories, with their successors, that wait to be linked.
    ///
    /// # Errors
    ///
    /// The store's error; [`Error::Integrity`] for a bad local id.
    pub async fn awaiting(
        &self,
        store: &StoreHandle,
        limit: u32,
    ) -> Result<Vec<(String, MemoryId, String)>, Error> {
        let rows: Vec<AwaitRow> = store
            .query_consistent(
                "SELECT original_id, local_id, awaits FROM import_map
                 WHERE scope_id = ?1 AND archive = ?2 AND kind = 'memories'
                    AND awaits IS NOT NULL ORDER BY original_id LIMIT ?3",
                self.params(vec![Value::from(limit)]),
            )
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.original_id, local_id(&row.local_id)?, row.awaits)))
            .collect()
    }

    /// Supersede `old`, stored as expired by this import, by `new`, and note
    /// `unlinked` when that is not possible: there is no `new`, or it would
    /// close a cycle (014 B-3). The counters follow what the update did.
    pub fn stage_link(
        &self,
        txn: &mut TxnBuilder,
        original: &str,
        old: MemoryId,
        new: Option<MemoryId>,
        unlinked: &str,
    ) {
        let ids = || {
            vec![
                Value::from(&self.scope),
                Value::from(old.to_string()),
                Value::from(new.map(|id| id.to_string())),
            ]
        };
        if new.is_some() {
            txn.push(Statement::with_params(
                "INSERT INTO scope_counter (scope_id, kind, status, count)
                 SELECT scope_id, kind, 'superseded', 0 FROM memory
                 WHERE scope_id = ?1 AND id = ?2
                 ON CONFLICT (scope_id, kind, status) DO NOTHING",
                vec![Value::from(&self.scope), Value::from(old.to_string())],
            ));
            txn.push(Statement::with_params(
                format!(
                    "UPDATE memory SET status = 'superseded', superseded_by = ?3,
                        record = json_set(record, '$.status',
                            json_object('state', 'superseded', 'by', ?3))
                     WHERE scope_id = ?1 AND id = ?2 AND status = 'expired'
                        AND EXISTS (SELECT 1 FROM memory WHERE scope_id = ?1 AND id = ?3)
                        AND 0 = (WITH RECURSIVE successors(id) AS (
                            VALUES (?3) UNION
                            SELECT m.superseded_by FROM memory m
                                JOIN successors s ON m.id = s.id
                            WHERE m.scope_id = ?1 AND m.superseded_by IS NOT NULL
                            LIMIT {MAX_CHAIN} + 1
                        ) SELECT COUNT(*) > {MAX_CHAIN} OR MAX(id = ?2) FROM successors)"
                ),
                ids(),
            ));
            // `changes()` is what the statement above did: one row or none.
            txn.push(Statement::with_params(
                "UPDATE scope_counter SET count = count
                    + CASE status WHEN 'superseded' THEN changes() ELSE -changes() END
                 WHERE scope_id = ?1 AND status IN ('superseded', 'expired')
                    AND kind = (SELECT kind FROM memory WHERE scope_id = ?1 AND id = ?2)",
                vec![Value::from(&self.scope), Value::from(old.to_string())],
            ));
        }
        txn.push(Statement::with_params(
            "INSERT INTO import_note (scope_id, archive, kind, record, note, count)
             SELECT ?1, ?4, 'memories', ?5, ?6, 1 FROM memory
             WHERE scope_id = ?1 AND id = ?2 AND status = 'expired'
                AND (?3 IS NULL OR superseded_by IS NOT ?3)
             ON CONFLICT (scope_id, archive, kind, record, note) DO UPDATE SET count = count + 1",
            {
                let mut params = ids();
                params.extend([
                    Value::from(self.archive.as_str()),
                    Value::from(original),
                    Value::from(unlinked),
                ]);
                params
            },
        ));
        txn.push(Statement::with_params(
            "UPDATE import_map SET awaits = NULL WHERE scope_id = ?1 AND archive = ?2
                AND kind = 'memories' AND original_id = ?3",
            self.params(vec![Value::from(original)]),
        ));
    }

    /// Note the memories for which the archive had no first provenance.
    #[must_use]
    pub fn note_unsourced(&self, note: &str) -> Statement {
        Statement::with_params(
            "INSERT OR IGNORE INTO import_note (scope_id, archive, kind, record, note, count)
             SELECT m.scope_id, m.archive, m.kind, m.original_id, ?3, 1 FROM import_map m
             WHERE m.scope_id = ?1 AND m.archive = ?2 AND m.kind = 'memories' AND NOT EXISTS (
                SELECT 1 FROM memory_source s WHERE s.scope_id = ?1
                    AND s.memory_id = m.local_id AND s.source_external_id = m.original_id
                    AND s.source_locator = ?2 AND json_extract(s.claimed, '$.ordinal') = 0
                    AND json_extract(s.claimed, '$.provenance') IS NOT NULL)",
            self.params(vec![Value::from(note)]),
        )
    }

    // ---- the graph (D-34) ----

    /// The memories among `originals` that speak for the archive's graph: this
    /// import stored them, and they are neither erased nor held back. With
    /// `literal`, only those whose text has it; with `ends`, only those with a
    /// mention of each of these entities here, or of what one was merged with.
    /// Local ids, sorted.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn supporters(
        &self,
        store: &StoreHandle,
        originals: &[String],
        literal: Option<&str>,
        ends: &[&str],
    ) -> Result<Vec<String>, Error> {
        let mut found = BTreeSet::new();
        for some in originals.chunks(1000) {
            let rows: Vec<Ids> = store
                .query_consistent(
                    format!(
                        "SELECT m.id AS id FROM {SUPPORTER}
                            AND i.original_id IN (SELECT value FROM json_each(?3))
                            AND (?4 IS NULL OR instr({TEXT}, CAST(?4 AS BLOB)) > 0)
                            AND NOT EXISTS (SELECT 1 FROM json_each(?5) JOIN entity named
                                ON named.scope_id = ?1 AND named.entity_id = value
                                WHERE NOT EXISTS (SELECT 1 FROM mention x JOIN entity e
                                    ON e.scope_id = x.scope_id AND e.entity_id = x.entity_id
                                    WHERE x.scope_id = ?1 AND x.memory_id = m.id
                                        AND COALESCE(e.merged_into, e.entity_id)
                                            = COALESCE(named.merged_into, named.entity_id)))"
                    ),
                    self.params(vec![
                        Value::from(list(some)?),
                        Value::from(literal.map(str::to_owned)),
                        Value::from(list(ends)?),
                    ]),
                )
                .await?;
            found.extend(rows.into_iter().map(|row| row.id));
        }
        Ok(found.into_iter().collect())
    }

    /// What the memories say at `ranges`, each an original id, a first byte, and
    /// a length. By the place in `ranges`, for those that speak for the
    /// archive's graph.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn surfaces(
        &self,
        store: &StoreHandle,
        ranges: &[(&str, u32, u32)],
    ) -> Result<BTreeMap<u32, Surface>, Error> {
        #[derive(Deserialize)]
        struct SurfaceRow {
            place: u32,
            #[serde(flatten)]
            surface: Surface,
        }
        let rows: Vec<SurfaceRow> = store
            .query_consistent(
                format!(
                    "SELECT r.key AS place, m.id AS local, substr({TEXT},
                        json_extract(r.value, '$[1]') + 1, json_extract(r.value, '$[2]')) AS said
                     FROM json_each(?3) r CROSS JOIN {SUPPORTER}
                        AND i.original_id = json_extract(r.value, '$[0]')"
                ),
                self.params(vec![Value::from(list(ranges)?)]),
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.place, row.surface))
            .collect())
    }

    /// What each of `originals`, records of `kind` in the graph, became.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn graph(
        &self,
        store: &StoreHandle,
        kind: &str,
        originals: &[String],
    ) -> Result<BTreeMap<String, MappedGraph>, Error> {
        let rows: Vec<GraphRow> = store
            .query_consistent(
                "SELECT original_id, local_id AS local, created, awaits FROM import_map
                 WHERE scope_id = ?1 AND archive = ?2 AND kind = ?3
                    AND original_id IN (SELECT value FROM json_each(?4))",
                self.params(vec![Value::from(kind), Value::from(list(originals)?)]),
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.original_id, row.mapped))
            .collect())
    }

    /// Whether this import made the local row `local` of `kind`.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn made(&self, store: &StoreHandle, kind: &str, local: &str) -> Result<bool, Error> {
        let rows: Vec<Ids> = store
            .query_consistent(
                "SELECT original_id AS id FROM import_map WHERE scope_id = ?1 AND archive = ?2
                    AND kind = ?3 AND local_id = ?4 AND created = 1 LIMIT 1",
                self.params(vec![Value::from(kind), Value::from(local)]),
            )
            .await?;
        Ok(!rows.is_empty())
    }

    fn named_params(&self, kind: &str, names: &[String]) -> Result<Vec<Value>, Error> {
        Ok(self.params(vec![Value::from(kind), Value::from(list(names)?)]))
    }

    /// How many entities of `kind` that this import did not make have one of
    /// `names`, which are normalized. It is read before the names are resolved.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn named(
        &self,
        store: &StoreHandle,
        kind: &str,
        names: &[String],
    ) -> Result<u32, Error> {
        #[derive(Deserialize)]
        struct Count {
            count: u32,
        }
        let rows: Vec<Count> = store
            .query_consistent(
                format!("SELECT ({NAMED}) AS count"),
                self.named_params(kind, names)?,
            )
            .await?;
        Ok(rows.first().map_or(0, |row| row.count))
    }

    /// Abort the transaction if [`Self::named`], which gave `count`, would give
    /// another now: the names may mean someone else since (D-37).
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] when the names do not serialize.
    pub fn guard_named(
        &self,
        kind: &str,
        names: &[String],
        count: u32,
    ) -> Result<Statement, Error> {
        let mut params = self.named_params(kind, names)?;
        params.push(Value::from(count));
        Ok(Statement::with_params(
            format!(
                "INSERT INTO import_run (scope_id, archive, started_by, started, touched, phase,
                    part, line)
                 SELECT NULL, NULL, '', 0, 0, 0, 0, 0 WHERE ?5 <> ({NAMED})"
            ),
            params,
        ))
    }

    /// Record what an original id of the graph became. With `if_changed`, only
    /// if the statement before this one changed a row.
    pub fn stage_graph(
        &self,
        txn: &mut TxnBuilder,
        kind: &str,
        original: &str,
        mapped: &MappedGraph,
        if_changed: bool,
    ) {
        txn.push(Statement::with_params(
            "INSERT INTO import_map
                (scope_id, archive, kind, original_id, local_id, created, awaits, marker)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, '' WHERE ?8 = 0 OR changes() > 0
             ON CONFLICT (scope_id, archive, kind, original_id) DO UPDATE SET
                local_id = excluded.local_id, created = excluded.created,
                awaits = excluded.awaits",
            self.params(vec![
                Value::from(kind),
                Value::from(original),
                Value::from(mapped.local.as_str()),
                Value::Integer(i64::from(mapped.created)),
                Value::from(mapped.awaits.clone()),
                Value::Integer(i64::from(if_changed)),
            ]),
        ));
    }

    /// Forget what an original id of the graph became.
    pub fn stage_graph_dropped(&self, txn: &mut TxnBuilder, kind: &str, original: &str) {
        txn.push(Statement::with_params(
            "DELETE FROM import_map WHERE scope_id = ?1 AND archive = ?2 AND kind = ?3
                AND kind <> 'memories' AND original_id = ?4",
            self.params(vec![Value::from(kind), Value::from(original)]),
        ));
    }

    /// Note something about a record if the statement before this one changed
    /// no row.
    pub fn stage_note_unchanged(&self, txn: &mut TxnBuilder, kind: &str, record: &str, note: &str) {
        txn.push(Statement::with_params(
            "INSERT INTO import_note (scope_id, archive, kind, record, note, count)
             SELECT ?1, ?2, ?3, ?4, ?5, 1 WHERE changes() = 0
             ON CONFLICT (scope_id, archive, kind, record, note) DO UPDATE SET count = count + 1",
            self.params(vec![
                Value::from(kind),
                Value::from(record),
                Value::from(note),
            ]),
        ));
    }

    /// The entity `original` no longer waits to be merged, if `merge` was made.
    pub fn stage_joined(&self, txn: &mut TxnBuilder, original: &str, merge: &str) {
        txn.push(Statement::with_params(
            "UPDATE import_map SET awaits = NULL WHERE scope_id = ?1 AND archive = ?2
                AND kind = 'entities' AND original_id = ?3 AND EXISTS (
                    SELECT 1 FROM import_map WHERE scope_id = ?1 AND archive = ?2
                        AND kind = 'entity_merges' AND original_id = ?4)",
            self.params(vec![Value::from(original), Value::from(merge)]),
        ));
    }

    /// Note the entities that still wait to be merged: the archive has no
    /// merge for them that could be made.
    #[must_use]
    pub fn note_unjoined(&self, note: &str) -> Statement {
        Statement::with_params(
            "INSERT OR IGNORE INTO import_note (scope_id, archive, kind, record, note, count)
             SELECT scope_id, archive, kind, original_id, ?3, 1 FROM import_map
             WHERE scope_id = ?1 AND archive = ?2 AND kind = 'entities' AND awaits IS NOT NULL",
            self.params(vec![Value::from(note)]),
        )
    }

    /// How many memories of the scope are erased. It only grows.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn erasures(&self, store: &StoreHandle) -> Result<u32, Error> {
        #[derive(Deserialize)]
        struct Count {
            count: u32,
        }
        let rows: Vec<Count> = store
            .query_consistent(
                "SELECT COUNT(*) AS count FROM memory WHERE scope_id = ?1 AND status = 'erased'",
                vec![Value::from(&self.scope)],
            )
            .await?;
        Ok(rows.first().map_or(0, |row| row.count))
    }

    /// Abort the transaction if a memory of the scope was erased since
    /// [`Self::erasures`] gave `count`: what was read then may quote it.
    #[must_use]
    pub fn guard_erasures(&self, count: u32) -> Statement {
        Statement::with_params(
            "INSERT INTO import_run (scope_id, archive, started_by, started, touched, phase,
                part, line)
             SELECT NULL, NULL, '', 0, 0, 0, 0, 0 WHERE ?2 <> (
                SELECT COUNT(*) FROM memory WHERE scope_id = ?1 AND status = 'erased')",
            vec![Value::from(&self.scope), Value::from(count)],
        )
    }

    /// The totals of the import as the store has them.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn totals(&self, store: &StoreHandle) -> Result<ImportTotals, Error> {
        let rows: Vec<TotalRow> = store
            .query_consistent(
                "SELECT '' AS note, COUNT(*) AS records, COALESCE(SUM(created), 0) AS total
                    FROM import_map WHERE scope_id = ?1 AND archive = ?2 AND kind = 'memories'
                 UNION ALL SELECT note, COUNT(*), SUM(count) FROM import_note
                    WHERE scope_id = ?1 AND archive = ?2 GROUP BY note",
                self.params(vec![]),
            )
            .await?;
        let mut totals = ImportTotals::default();
        for row in rows {
            if row.note.is_empty() {
                totals.stored = row.total;
                totals.merged = row.records.saturating_sub(row.total);
            } else {
                totals.notes.insert(row.note, (row.records, row.total));
            }
        }
        Ok(totals)
    }

    /// The records that carry `note`, in order, after `after`.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a `limit` of zero or above
    /// [`MAX_NOTED_ROWS`]; the store's error.
    pub async fn noted(
        &self,
        store: &StoreHandle,
        note: &str,
        after: Option<&NotedRecord>,
        limit: u32,
    ) -> Result<Vec<NotedRecord>, Error> {
        if limit == 0 || limit > MAX_NOTED_ROWS {
            return Err(Error::Validation(format!(
                "a page of {limit} rows is not between 1 and {MAX_NOTED_ROWS}"
            )));
        }
        let (kind, record) = after.map_or(("", ""), |row| (&row.kind, &row.record));
        store
            .query_consistent(
                "SELECT kind, record, count FROM import_note
                 WHERE scope_id = ?1 AND archive = ?2 AND note = ?3 AND (kind, record) > (?4, ?5)
                 ORDER BY kind, record LIMIT ?6",
                self.params(vec![
                    Value::from(note),
                    Value::from(kind),
                    Value::from(record),
                    Value::from(limit),
                ]),
            )
            .await
    }
}

/// The memories `m` that speak for the graph of an archive, with their mapping
/// `i`. One that was here before does not: the archive says nothing about it.
const SUPPORTER: &str =
    "import_map i JOIN memory m ON m.scope_id = i.scope_id AND m.id = i.local_id
    WHERE i.scope_id = ?1 AND i.archive = ?2 AND i.kind = 'memories' AND i.created = 1
        AND m.status NOT IN ('erased', 'quarantined')";

/// The entities of kind `?3` with a normalized name in `?4`, without those the
/// import made.
const NAMED: &str = "SELECT COUNT(DISTINCT e.entity_id) FROM entity_alias a JOIN entity e
        ON e.scope_id = a.scope_id AND e.entity_id = a.entity_id
    WHERE a.scope_id = ?1 AND e.kind = ?3 AND a.normalized IN (SELECT value FROM json_each(?4))
        AND NOT EXISTS (SELECT 1 FROM import_map i WHERE i.scope_id = ?1 AND i.archive = ?2
            AND i.kind = 'entities' AND i.local_id = e.entity_id AND i.created = 1)";

/// The text of a memory `m`, as the bytes a range counts.
const TEXT: &str = "CAST(json_extract(m.record, '$.body.text') AS BLOB)";

/// Whether one of the original ids whose markers are `?2`, or one of the
/// memories `?3`, was erased from the scope `?1`. A mapping whose memory is
/// gone says so as well as a marker does: a binary from before these tables
/// erases the memory and leaves the mapping (D-21).
const ERASED_HERE: &str = "EXISTS (SELECT 1 FROM import_erased WHERE scope_id = ?1
        AND marker IN (SELECT value FROM json_each(?2)))
    OR EXISTS (SELECT 1 FROM import_map gone WHERE gone.scope_id = ?1 AND gone.kind = 'memories'
        AND gone.marker IN (SELECT value FROM json_each(?2))
        AND NOT EXISTS (SELECT 1 FROM memory WHERE scope_id = ?1 AND id = gone.local_id
            AND status <> 'erased'))
    OR EXISTS (SELECT 1 FROM memory WHERE scope_id = ?1 AND status = 'erased'
        AND id IN (SELECT value FROM json_each(?3)))";

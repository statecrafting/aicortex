//! Writing an archive (spec 042 B-1, B-3, FR-006).
//!
//! The writer reads through [`ReadStore`], so it cannot change the store, and
//! hands the archive to an [`ArchiveSink`] as it goes: what it holds at once is
//! one page of rows and one unfinished file per kind of record.
//!
//! Three rules keep an archive to what it may hold:
//!
//! - **One scope.** Every statement names the scope in its own predicate, and
//!   an id a record carries is written only if it names a row of that scope.
//! - **Nothing erased.** Reads go through the leader, because a replica that
//!   lags could still hold what was erased. Names and literals the graph kept
//!   from erased memories are withheld, and an erasure that commits during the
//!   export fails it: bytes already sent cannot be called back, but without
//!   its manifest an archive is not one.
//! - **Named tables only.** A kind is written because a function here writes
//!   it. A table a later spec adds is out until someone puts it in.
//!
//! Rows are read in the order that keeps references whole: what refers comes
//! before what is referred to, and no row referred to is ever deleted while
//! its scope lives.

use std::collections::{BTreeMap, BTreeSet};

use aicortex_store::{HistoryEvent, ReadStore, ScopeId, history};
use aicortex_types::{Actor, ActorKind, Memory, MemoryId, Provenance, Scope, Status, TrustClass};
use rahi_store::Value;
use rahi_types::{Error, UnixSeconds};
use ring::digest::{Context, SHA256, digest};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::coordination::KINDS as SECTION;
use super::read::{MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_LINE_BYTES};
use super::{
    ActorRecord, COORDINATION_VERSION, ContradictionRecord, ConversationRecord, EdgeRecord,
    EntityMergeRecord, EntityRecord, ExtractorRecord, FORMAT_NAME, FORMAT_VERSION, FileEntry,
    ImportanceRecord, Kind, LifecycleRecord, MANIFEST_PATH, Manifest, MediaRecord, MemoryRecord,
    MentionRecord, ModelDescriptor, Origin, OverBound, OverrideRecord, Producer, ProvenanceRecord,
    RECORD_VERSION, ScopeDescriptor, SectionRecord, SourceRecord, TrustRecord,
};
use crate::adapter::BoxFuture;

/// How much of one kind of record is held before it is written as a file.
pub const DEFAULT_PART_BYTES: usize = 4 * 1024 * 1024;

/// Rows per read. A memory body is at most 64 KiB by default, so a page of
/// memories is a few megabytes at worst.
pub(super) const PAGE: usize = 100;

/// Where an archive goes, in order, as it is made.
pub trait ArchiveSink: Send {
    /// Take the next bytes. Returning later slows the export down; returning
    /// an error stops it.
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), Error>>;
}

impl ArchiveSink for Vec<u8> {
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), Error>> {
        self.extend_from_slice(&bytes);
        Box::pin(async { Ok(()) })
    }
}

/// A bounded channel: a slow reader slows the export, and one that goes away
/// ends it.
impl ArchiveSink for tokio::sync::mpsc::Sender<Vec<u8>> {
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.send(bytes)
                .await
                .map_err(|_| Error::Io("the reader of the export went away".to_owned()))
        })
    }
}

/// What an export includes and how it is cut into files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportOptions {
    /// Include the active model's vectors (B-3, D-1). Off by default.
    pub embeddings: bool,
    /// Include the scope's coordination (spec 045 D-44). Off by default. The caller has
    /// decided that whoever asks may see the whole of it.
    pub coordination: bool,
    /// The size at which a file is ended and the next one begun.
    pub part_bytes: usize,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            embeddings: false,
            coordination: false,
            part_bytes: DEFAULT_PART_BYTES,
        }
    }
}

/// Write the archive of `scope` to `sink` and return its manifest.
///
/// The caller has already decided that the principal may read the scope (B-9);
/// nothing here does. The same store contents, options, and `now` give the
/// same bytes. A scope never written to gives a valid archive of nothing.
///
/// # Errors
///
/// [`Error::Conflict`] when something in the scope was erased while the export
/// ran; the store's and the sink's errors; [`Error::Integrity`] for a stored
/// row that does not read back. After any error the sink holds an archive with
/// no manifest, which no reader accepts.
pub async fn export<S: ReadStore, K: ArchiveSink>(
    store: &S,
    scope: &Scope,
    options: &ExportOptions,
    now: UnixSeconds,
    sink: &mut K,
) -> Result<Manifest, Error> {
    let mut run = Run {
        store,
        scope,
        id: ScopeId::of(scope),
        out: Archive::new(sink, options),
    };
    let before = run.erased().await?;
    let coordination = run.coordination_erased().await?;
    let created = run.created().await?;
    run.graph().await?;
    run.claims().await?;
    let embeddings = if options.embeddings {
        run.embeddings().await?
    } else {
        None
    };
    if options.coordination {
        run.coordination().await?;
    }
    run.merged_captures().await?;
    run.memories().await?;
    run.out.finish_parts().await?;
    let same = !options.coordination || run.coordination_erased().await? == coordination;
    if !same || run.erased().await? != before {
        return Err(Error::Conflict(
            "something in this scope was erased while it was exported; export it again".to_owned(),
        ));
    }
    let scope = ScopeDescriptor {
        owner: scope.owner.as_str().to_owned(),
        kind: scope.kind.label().to_owned(),
        key: scope.kind.key().map(str::to_owned),
        created,
    };
    let coordination = options.coordination.then(|| SectionRecord {
        version: COORDINATION_VERSION.to_owned(),
    });
    run.out.finish(scope, embeddings, coordination, now).await
}

/// One kind's unfinished file.
#[derive(Default)]
struct Part {
    bytes: Vec<u8>,
    records: u64,
    number: u32,
}

/// The tar stream, and what the manifest will say about it.
pub(super) struct Archive<'a, K> {
    sink: &'a mut K,
    tar: tar::Builder<Vec<u8>>,
    parts: BTreeMap<Kind, Part>,
    counts: BTreeMap<String, u64>,
    files: Vec<FileEntry>,
    over_bounds: Vec<OverBound>,
    pub(super) part_bytes: usize,
}

impl<'a, K: ArchiveSink> Archive<'a, K> {
    fn new(sink: &'a mut K, options: &ExportOptions) -> Self {
        Self {
            sink,
            tar: tar::Builder::new(Vec::new()),
            parts: BTreeMap::new(),
            // Nothing says that a section could be there which is not.
            counts: Kind::ALL
                .iter()
                .filter(|kind| options.coordination || !SECTION.contains(kind))
                .map(|kind| (kind.label().to_owned(), 0))
                .collect(),
            files: Vec::new(),
            over_bounds: Vec::new(),
            part_bytes: options.part_bytes,
        }
    }

    /// Add one record to its kind's file. Returns whether the file is full.
    pub(super) fn append(&mut self, kind: Kind, record: &impl Serialize) -> Result<bool, Error> {
        let part = self.parts.entry(kind).or_default();
        let start = part.bytes.len();
        serde_json::to_writer(&mut part.bytes, record).map_err(|error| {
            Error::Integrity(format!(
                "a {} record does not serialize: {error}",
                kind.label()
            ))
        })?;
        part.bytes.push(b'\n');
        part.records += 1;
        if part.bytes.len() - start > MAX_LINE_BYTES {
            self.over_bounds.push(OverBound {
                path: format!("{}/{:06}.ndjson", kind.label(), part.number + 1),
                line: Some(part.records),
            });
        }
        *self.counts.entry(kind.label().to_owned()).or_default() += 1;
        Ok(part.bytes.len() >= self.part_bytes)
    }

    pub(super) async fn record(
        &mut self,
        kind: Kind,
        record: &impl Serialize,
    ) -> Result<(), Error> {
        if self.append(kind, record)? {
            self.end_part(kind).await?;
        }
        Ok(())
    }

    /// Write a kind's unfinished file, if it has one, and return its number.
    pub(super) async fn end_part(&mut self, kind: Kind) -> Result<Option<u32>, Error> {
        let Some(part) = self.parts.get_mut(&kind).filter(|part| part.records > 0) else {
            return Ok(None);
        };
        part.number += 1;
        let number = part.number;
        let bytes = std::mem::take(&mut part.bytes);
        let records = std::mem::take(&mut part.records);
        let path = format!("{}/{number:06}.ndjson", kind.label());
        self.file(path, kind.label(), records, bytes).await?;
        Ok(Some(number))
    }

    async fn finish_parts(&mut self) -> Result<(), Error> {
        for kind in Kind::ALL {
            self.end_part(*kind).await?;
        }
        Ok(())
    }

    pub(super) async fn file(
        &mut self,
        path: String,
        kind: &str,
        records: u64,
        bytes: Vec<u8>,
    ) -> Result<(), Error> {
        self.files.push(FileEntry {
            path: path.clone(),
            kind: kind.to_owned(),
            records,
            bytes: bytes.len() as u64,
            sha256: hex(digest(&SHA256, &bytes).as_ref()),
        });
        self.entry(&path, &bytes).await
    }

    /// One tar entry: a plain file whose header says nothing about the host.
    async fn entry(&mut self, path: &str, bytes: &[u8]) -> Result<(), Error> {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(bytes.len() as u64);
        self.tar
            .append_data(&mut header, path, bytes)
            .map_err(|error| Error::Io(format!("archive entry {path}: {error}")))?;
        let ready = std::mem::take(self.tar.get_mut());
        self.sink.write(ready).await
    }

    async fn finish(
        mut self,
        scope: ScopeDescriptor,
        embeddings: Option<ModelDescriptor>,
        coordination: Option<SectionRecord>,
        now: UnixSeconds,
    ) -> Result<Manifest, Error> {
        let mut content = Context::new(&SHA256);
        for file in &self.files {
            content.update(format!("{}  {}\n", file.sha256, file.path).as_bytes());
        }
        // A person must be able to take their data out, so what no reader has
        // to accept is written all the same, and named here.
        for file in &self.files {
            if file.bytes > MAX_ENTRY_BYTES {
                self.over_bounds.push(OverBound {
                    path: file.path.clone(),
                    line: None,
                });
            }
        }
        if self.files.len() > MAX_ENTRIES {
            self.over_bounds.push(OverBound {
                path: MANIFEST_PATH.to_owned(),
                line: None,
            });
        }
        let manifest = Manifest {
            format: FORMAT_NAME.to_owned(),
            format_version: FORMAT_VERSION.to_owned(),
            produced_by: Producer {
                name: "aicortex".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            exported_at: now.get(),
            scope,
            counts: std::mem::take(&mut self.counts),
            embeddings,
            coordination,
            files: std::mem::take(&mut self.files),
            content_digest: hex(content.finish().as_ref()),
            over_bounds: Some(std::mem::take(&mut self.over_bounds))
                .filter(|over| !over.is_empty()),
        };
        let mut bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| {
            Error::Integrity(format!("the manifest does not serialize: {error}"))
        })?;
        bytes.push(b'\n');
        self.entry(MANIFEST_PATH, &bytes).await?;
        let end = self
            .tar
            .into_inner()
            .map_err(|error| Error::Io(format!("the end of the archive: {error}")))?;
        self.sink.write(end).await?;
        Ok(manifest)
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// One export: the scope, and the archive it is written to.
pub(super) struct Run<'a, S, K> {
    pub(super) store: &'a S,
    scope: &'a Scope,
    pub(super) id: ScopeId,
    pub(super) out: Archive<'a, K>,
}

/// Which of a set of memory ids are of this scope.
pub(super) type Known = BTreeSet<String>;

#[derive(Deserialize)]
struct ErasedRow {
    memories: u64,
    claims: u64,
}

#[derive(Deserialize)]
struct CreatedRow {
    created: u64,
}

#[derive(Deserialize)]
struct KnownRow {
    id: String,
}

#[derive(Deserialize)]
struct EntityRow {
    id: String,
    kind: String,
    canonical: String,
    aliases: String,
    first_seen: u64,
    last_seen: u64,
    merged_into: Option<String>,
    merged_at: Option<u64>,
}

#[derive(Deserialize)]
struct EdgeRow {
    id: String,
    subject: String,
    predicate: String,
    object_entity: Option<String>,
    object_literal: Option<String>,
    sources: String,
    confidence: u32,
    extractor: String,
    extractor_version: u32,
    valid_from: u64,
    valid_until: Option<u64>,
    status: String,
    created: u64,
}

#[derive(Deserialize)]
struct CaptureRow {
    memory_id: String,
    ordinal: u32,
    source_system: String,
    source_external_id: Option<String>,
    source_locator: Option<String>,
    captured_at: u64,
    ingested_at: u64,
    extractor_name: Option<String>,
    extractor_version: Option<String>,
    claimed: Option<String>,
    actor: Option<String>,
}

#[derive(Deserialize)]
struct MemoryRow {
    id: String,
    record: String,
    valid_until: Option<u64>,
    origin_erased: i64,
    claimed: Option<String>,
}

const ERASED_SQL: &str = "SELECT
    (SELECT COUNT(*) FROM memory WHERE scope_id = ?1 AND status = 'erased') AS memories,
    (SELECT COUNT(*) FROM claim_history WHERE scope_id = ?1 AND erased = 1) AS claims";

const KNOWN_SQL: &str = "SELECT id FROM memory
    WHERE scope_id = ?1 AND id IN (SELECT value FROM json_each(?2))";

// Every paged statement binds the scope as ?1, the page length as ?2, and the
// key of the last row read from ?3 on.

const MENTIONS_SQL: &str = "SELECT 1 AS schema_version, memory_id, entity_id,
        byte_start AS start, byte_end AS \"end\", confidence, extractor, extractor_version
    FROM mention WHERE scope_id = ?1 AND (memory_id, byte_start, byte_end) > (?3, ?4, ?5)
    ORDER BY memory_id, byte_start, byte_end LIMIT ?2";

const CONTRADICTIONS_SQL: &str = "SELECT 1 AS schema_version, contradiction_id AS id, edge_a,
        edge_b, subject, predicate, detected, status
    FROM contradiction WHERE scope_id = ?1 AND contradiction_id > ?3
    ORDER BY contradiction_id LIMIT ?2";

/// The literal is text out of the edge's sources, so it goes when they are all
/// gone, whatever the edge's own status says by then (017 FR-006).
const EDGES_SQL: &str = "SELECT edge_id AS id, subject, predicate, object_entity,
        CASE WHEN sources <> '[]' THEN object_literal END AS object_literal,
        sources, confidence, extractor, extractor_version, valid_from, valid_until, status, created
    FROM (SELECT e.*, (SELECT json_group_array(s.memory_id) FROM edge_source s
            JOIN memory m ON m.scope_id = s.scope_id AND m.id = s.memory_id
            WHERE s.scope_id = e.scope_id AND s.edge_id = e.edge_id
              AND m.status <> 'erased') AS sources
        FROM edge e WHERE e.scope_id = ?1 AND e.edge_id > ?3 ORDER BY e.edge_id LIMIT ?2)
    ORDER BY edge_id";

const MERGES_SQL: &str = "SELECT 1 AS schema_version, merge_id AS id, survivor, absorbed,
        merged_at, retain_until, reversed_at
    FROM entity_merge WHERE scope_id = ?1 AND merge_id > ?3 ORDER BY merge_id LIMIT ?2";

/// An entity's names are text out of the memories that mention it. So a name
/// is read back from the bodies: it counts while a memory that is not erased
/// states it, as 017 B-11 says: where a mention points, or for a concept in
/// the wiki link it points at (031 B-5). A mention of a merged entity is
/// recorded on the survivor, whose mentions therefore vouch for both.
const ENTITIES_SQL: &str = "SELECT e.entity_id AS id, e.kind AS kind, e.canonical AS canonical,
        (SELECT json_group_array(a.alias) FROM entity_alias a
            WHERE a.scope_id = e.scope_id AND a.entity_id = e.entity_id AND EXISTS (
                SELECT 1 FROM (
                    SELECT substr(CAST(json_extract(m.record, '$.body.text') AS BLOB),
                        x.byte_start + 1, x.byte_end - x.byte_start) AS said
                    FROM mention x
                    JOIN memory m ON m.scope_id = x.scope_id AND m.id = x.memory_id
                    WHERE x.scope_id = e.scope_id AND x.entity_id IN (e.entity_id, e.merged_into)
                      AND m.status <> 'erased')
                WHERE said = CAST(a.alias AS BLOB) OR (e.kind = 'concept'
                    AND substr(said, 1, 2) = CAST('[[' AS BLOB)
                    AND instr(said, CAST(a.alias AS BLOB)) > 0)
            )) AS aliases,
        e.first_seen AS first_seen, e.last_seen AS last_seen,
        e.merged_into AS merged_into, e.merged_at AS merged_at
    FROM entity e WHERE e.scope_id = ?1 AND e.entity_id > ?3 ORDER BY e.entity_id LIMIT ?2";

const CAPTURES_SQL: &str = "SELECT memory_id, ordinal, source_system, source_external_id,
        source_locator, captured_at, ingested_at, extractor_name, extractor_version, claimed, actor
    FROM memory_source WHERE scope_id = ?1 AND ordinal > 0 AND (memory_id, ordinal) > (?3, ?4)
    ORDER BY memory_id, ordinal LIMIT ?2";

const MEMORIES_SQL: &str = "SELECT id, record, valid_until, origin_erased,
        (SELECT s.claimed FROM memory_source s WHERE s.scope_id = memory.scope_id
            AND s.memory_id = memory.id AND s.ordinal = 0) AS claimed
    FROM memory WHERE scope_id = ?1 AND id > ?3 ORDER BY id LIMIT ?2";

pub(super) fn text(value: &str) -> Value {
    Value::from(value)
}

pub(super) fn int(value: u64) -> Value {
    Value::Integer(i64::try_from(value).unwrap_or(i64::MAX))
}

pub(super) fn parse<T: DeserializeOwned>(what: &str, document: &str) -> Result<T, Error> {
    serde_json::from_str(document)
        .map_err(|error| Error::Integrity(format!("a stored {what} does not read back: {error}")))
}

pub(super) fn json(what: &str, value: &impl Serialize) -> Result<Json, Error> {
    serde_json::to_value(value)
        .map_err(|error| Error::Integrity(format!("a {what} does not serialize: {error}")))
}

impl<S: ReadStore, K: ArchiveSink> Run<'_, S, K> {
    pub(super) async fn rows<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        after: &[Value],
    ) -> Result<Vec<T>, Error> {
        let mut params = vec![Value::from(&self.id), int(PAGE as u64)];
        params.extend_from_slice(after);
        self.store.query_consistent(sql, params).await
    }

    /// Write every row a paged statement returns, in key order.
    async fn copy<Row, Record>(
        &mut self,
        kind: Kind,
        sql: &'static str,
        first: Vec<Value>,
        key: impl Fn(&Row) -> Vec<Value> + Send,
        convert: impl Fn(Row) -> Result<Record, Error> + Send,
    ) -> Result<(), Error>
    where
        Row: DeserializeOwned + Send + 'static,
        Record: Serialize + Send + Sync,
    {
        let mut after = first;
        loop {
            let rows: Vec<Row> = self.rows(sql, &after).await?;
            let more = rows.len() == PAGE;
            if let Some(last) = rows.last() {
                after = key(last);
            }
            for row in rows {
                let record = convert(row)?;
                self.out.record(kind, &record).await?;
            }
            if !more {
                return Ok(());
            }
        }
    }

    /// How many memories and claims of the scope are erased. It only grows.
    async fn erased(&self) -> Result<(u64, u64), Error> {
        let rows: Vec<ErasedRow> = self
            .store
            .query_consistent(ERASED_SQL, vec![Value::from(&self.id)])
            .await?;
        rows.first()
            .map(|row| (row.memories, row.claims))
            .ok_or_else(|| Error::Integrity("a count returned no row".to_owned()))
    }

    async fn created(&self) -> Result<Option<u64>, Error> {
        let rows: Vec<CreatedRow> = self
            .store
            .query_consistent(
                "SELECT created FROM scope WHERE scope_id = ?1",
                vec![Value::from(&self.id)],
            )
            .await?;
        Ok(rows.first().map(|row| row.created))
    }

    pub(super) async fn known(&self, ids: &BTreeSet<MemoryId>) -> Result<Known, Error> {
        if ids.is_empty() {
            return Ok(Known::new());
        }
        let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
        let ids = json("list of ids", &ids)?.to_string();
        let rows: Vec<KnownRow> = self
            .store
            .query_consistent(KNOWN_SQL, vec![Value::from(&self.id), Value::from(ids)])
            .await?;
        Ok(rows.into_iter().map(|row| row.id).collect())
    }

    async fn graph(&mut self) -> Result<(), Error> {
        self.copy(
            Kind::Mentions,
            MENTIONS_SQL,
            vec![text(""), int(0), int(0)],
            |row: &MentionRecord| vec![text(&row.memory_id), int(row.start), int(row.end)],
            Ok,
        )
        .await?;
        self.copy(
            Kind::Contradictions,
            CONTRADICTIONS_SQL,
            vec![text("")],
            |row: &ContradictionRecord| vec![text(&row.id)],
            Ok,
        )
        .await?;
        self.copy(
            Kind::Edges,
            EDGES_SQL,
            vec![text("")],
            |row: &EdgeRow| vec![text(&row.id)],
            edge,
        )
        .await?;
        self.copy(
            Kind::EntityMerges,
            MERGES_SQL,
            vec![text("")],
            |row: &EntityMergeRecord| vec![text(&row.id)],
            Ok,
        )
        .await?;
        self.copy(
            Kind::Entities,
            ENTITIES_SQL,
            vec![text("")],
            |row: &EntityRow| vec![text(&row.id)],
            entity,
        )
        .await
    }

    async fn merged_captures(&mut self) -> Result<(), Error> {
        self.copy(
            Kind::Provenance,
            CAPTURES_SQL,
            vec![text(""), int(0)],
            |row: &CaptureRow| vec![text(&row.memory_id), int(row.ordinal.into())],
            capture,
        )
        .await
    }

    async fn memories(&mut self) -> Result<(), Error> {
        let mut after = text("");
        loop {
            let rows: Vec<MemoryRow> = self.rows(MEMORIES_SQL, &[after.clone()]).await?;
            let more = rows.len() == PAGE;
            let mut page = Vec::with_capacity(rows.len());
            let mut ids = BTreeSet::new();
            for row in rows {
                after = text(&row.id);
                let memory: Memory = parse("memory", &row.record)?;
                let past = history(self.store, self.scope, memory.id).await?;
                ids.extend(memory.status.superseded_by());
                ids.extend(named(&memory.provenance));
                ids.extend(past.events.iter().filter_map(|event| event.related));
                page.push((row, memory, past));
            }
            let known = self.known(&ids).await?;
            for (row, memory, past) in page {
                for event in past.events {
                    let record = lifecycle(memory.id, event, &known);
                    self.out.record(Kind::Lifecycle, &record).await?;
                }
                if memory.status != Status::Erased {
                    let record = ProvenanceRecord {
                        schema_version: RECORD_VERSION,
                        memory_id: memory.id.to_string(),
                        ordinal: 0,
                        origin: Origin {
                            claimed: claimed(row.claimed.as_deref())?,
                            ..origin(&memory.provenance, &known)?
                        },
                    };
                    self.out.record(Kind::Provenance, &record).await?;
                }
                let record = memory_record(memory, &row, past.truncated, &known);
                self.out.record(Kind::Memories, &record).await?;
            }
            if !more {
                return Ok(());
            }
        }
    }
}

/// Every memory a provenance names.
pub(super) fn named(provenance: &Provenance) -> BTreeSet<MemoryId> {
    provenance
        .derived_from
        .iter()
        .copied()
        .chain(provenance.spans.iter().map(|span| span.source))
        .collect()
}

fn present(id: MemoryId, known: &Known) -> Option<String> {
    let id = id.to_string();
    known.contains(&id).then_some(id)
}

fn some<T>(items: Vec<T>) -> Option<Vec<T>> {
    (!items.is_empty()).then_some(items)
}

pub(super) fn origin(provenance: &Provenance, known: &Known) -> Result<Origin, Error> {
    Ok(Origin {
        source: SourceRecord {
            system: provenance.source.system.as_str().to_owned(),
            external_id: provenance.source.external_id.clone(),
            locator: provenance.source.locator.clone(),
        },
        captured_at: provenance.captured_at.get(),
        ingested_at: provenance.ingested_at.get(),
        extractor: provenance.extractor.as_ref().map(|by| ExtractorRecord {
            name: by.name.clone(),
            version: by.version.clone(),
        }),
        derived_from: some(
            provenance
                .derived_from
                .iter()
                .filter_map(|id| present(*id, known))
                .collect(),
        ),
        spans: some(
            provenance
                .spans
                .iter()
                .filter(|span| present(span.source, known).is_some())
                .map(|span| json("source span", span))
                .collect::<Result<_, _>>()?,
        ),
        conversation: provenance
            .conversation
            .as_ref()
            .map(|turn| ConversationRecord {
                id: turn.id.as_str().to_owned(),
                turn: turn.turn,
            }),
        admission: provenance.admission.as_ref().map(|by| OverrideRecord {
            reason_code: by.reason_code.clone(),
            by: by.by.as_str().to_owned(),
            decision: by.decision.as_str().to_owned(),
        }),
        claimed: None,
        actor: None,
    })
}

fn capture(row: CaptureRow) -> Result<ProvenanceRecord, Error> {
    Ok(ProvenanceRecord {
        schema_version: RECORD_VERSION,
        memory_id: row.memory_id,
        ordinal: row.ordinal,
        origin: Origin {
            source: SourceRecord {
                system: row.source_system,
                external_id: row.source_external_id,
                locator: row.source_locator,
            },
            captured_at: row.captured_at,
            ingested_at: row.ingested_at,
            extractor: row
                .extractor_name
                .zip(row.extractor_version)
                .map(|(name, version)| ExtractorRecord { name, version }),
            claimed: claimed(row.claimed.as_deref())?,
            actor: row
                .actor
                .map(|by| parse("capture's actor", &by).map(actor))
                .transpose()?,
            ..Default::default()
        },
    })
}

/// What the archive a capture was imported from said of it (D-20).
fn claimed(document: Option<&str>) -> Result<Option<Json>, Error> {
    document
        .map(|text| parse("claimed origin", text))
        .transpose()
}

pub(super) fn actor(by: Actor) -> ActorRecord {
    let kind = by.kind.label().to_owned();
    let (client, model) = match by.kind {
        ActorKind::Agent { origin } => (origin.client, origin.model),
        ActorKind::Human | ActorKind::System | ActorKind::Import => (None, None),
    };
    ActorRecord {
        kind,
        id: by.id.as_str().to_owned(),
        label: by.label,
        client,
        model,
    }
}

fn trust(class: &TrustClass) -> TrustRecord {
    TrustRecord {
        class: class.label().to_owned(),
        promoted_by: class.promotion().map(|by| by.by().as_str().to_owned()),
        decision: class
            .promotion()
            .map(|by| by.decision().as_str().to_owned()),
    }
}

fn lifecycle(memory: MemoryId, event: HistoryEvent, known: &Known) -> LifecycleRecord {
    LifecycleRecord {
        schema_version: RECORD_VERSION,
        memory_id: memory.to_string(),
        event: event.event.label().to_owned(),
        at: event.at,
        related: event.related.and_then(|id| present(id, known)),
        decision: event.decision,
    }
}

fn memory_record(memory: Memory, row: &MemoryRow, truncated: bool, known: &Known) -> MemoryRecord {
    let mut record = MemoryRecord {
        schema_version: RECORD_VERSION,
        id: memory.id.to_string(),
        kind: memory.kind.label().to_owned(),
        status: memory.status.label().to_owned(),
        superseded_by: memory
            .status
            .superseded_by()
            .and_then(|id| present(id, known)),
        created: memory.created.get(),
        updated: memory.updated.get(),
        valid_until: None,
        origin_erased: row.origin_erased != 0,
        history_truncated: truncated,
        ..Default::default()
    };
    if memory.status == Status::Erased {
        return record;
    }
    record.valid_until = row.valid_until;
    record.trust = Some(trust(&memory.trust));
    record.actor = Some(actor(memory.actor));
    record.importance = Some(ImportanceRecord {
        base: memory.importance.base(),
        last_used: memory.importance.last_used().get(),
        uses: memory.importance.uses(),
    });
    record.record_version = Some(memory.schema_version);
    record.text = Some(memory.body.text);
    record.title = memory.body.title;
    record.media = some(
        memory
            .body
            .media
            .into_iter()
            .map(|media| MediaRecord {
                digest: media.digest.as_str().to_owned(),
                media_type: media.media_type,
                bytes: media.bytes,
            })
            .collect(),
    );
    record
}

fn entity(row: EntityRow) -> Result<EntityRecord, Error> {
    let mut aliases: Vec<String> = parse("list of aliases", &row.aliases)?;
    aliases.sort();
    Ok(EntityRecord {
        schema_version: RECORD_VERSION,
        id: row.id,
        kind: row.kind,
        canonical: Some(row.canonical).filter(|name| aliases.contains(name)),
        aliases,
        first_seen: row.first_seen,
        last_seen: row.last_seen,
        merged_into: row.merged_into,
        merged_at: row.merged_at,
    })
}

fn edge(row: EdgeRow) -> Result<EdgeRecord, Error> {
    let mut sources: Vec<String> = parse("list of edge sources", &row.sources)?;
    sources.sort();
    Ok(EdgeRecord {
        schema_version: RECORD_VERSION,
        id: row.id,
        subject: row.subject,
        predicate: row.predicate,
        object_entity: row.object_entity,
        object_literal: row.object_literal,
        sources,
        confidence: row.confidence,
        extractor: row.extractor,
        extractor_version: row.extractor_version,
        valid_from: row.valid_from,
        valid_until: row.valid_until,
        status: row.status,
        created: row.created,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use std::io::Cursor;

    use super::super::read::{MAX_MANIFEST_BYTES, Position, ReadError, verify};
    use super::*;

    /// An archive of entity merges with ids of `lengths` bytes, split at the
    /// size every export uses.
    async fn written(lengths: impl IntoIterator<Item = usize>) -> (Vec<u8>, Manifest) {
        let mut bytes = Vec::new();
        let mut out = Archive::new(&mut bytes, &ExportOptions::default());
        for length in lengths {
            let record = EntityMergeRecord {
                schema_version: RECORD_VERSION,
                survivor: "s".repeat(length),
                ..EntityMergeRecord::default()
            };
            out.record(Kind::EntityMerges, &record).await.unwrap();
        }
        out.finish_parts().await.unwrap();
        let scope = ScopeDescriptor {
            owner: "alice".to_owned(),
            kind: "personal".to_owned(),
            key: None,
            created: None,
        };
        let manifest = out
            .finish(scope, None, None, UnixSeconds::new(1))
            .await
            .unwrap();
        (bytes, manifest)
    }

    #[tokio::test]
    async fn an_archive_split_at_the_writers_size_reads_back() {
        // Forty records of half a file each, and the largest line of all.
        let mut lengths = vec![DEFAULT_PART_BYTES / 2; 40];
        lengths.push(MAX_LINE_BYTES - 200);
        let (bytes, manifest) = written(lengths.clone()).await;
        assert_eq!(manifest.over_bounds, None);
        assert!(manifest.files.len() > 13);
        assert!(
            manifest
                .files
                .iter()
                .all(|file| file.bytes < MAX_ENTRY_BYTES / 2)
        );
        let verified = verify(&bytes[..]).unwrap();
        let read: Vec<usize> = verified
            .records::<EntityMergeRecord, _>(Cursor::new(&bytes), Position::default())
            .map(|record| record.unwrap().1.survivor.len())
            .collect();
        assert_eq!(read, lengths);
    }

    #[tokio::test]
    async fn a_record_no_reader_has_to_accept_is_written_and_named() {
        let (bytes, manifest) = written([10, MAX_LINE_BYTES, 10]).await;
        let named = OverBound {
            path: "entity_merges/000001.ndjson".to_owned(),
            line: Some(2),
        };
        assert_eq!(manifest.over_bounds, Some(vec![named]));
        assert_eq!(manifest.counts["entity_merges"], 3);
        let error = verify(&bytes[..]).unwrap_err();
        assert!(
            matches!(error, ReadError::LineTooLong { line: 2, .. }),
            "{error}"
        );
    }

    #[test]
    fn a_manifest_of_the_most_files_is_within_its_own_bound() {
        let longest = Kind::ALL
            .iter()
            .map(|kind| kind.label().len())
            .max()
            .unwrap();
        let file = FileEntry {
            path: format!("{}/{MAX_ENTRIES:06}.ndjson", "d".repeat(longest)),
            kind: "k".repeat(longest.max("embedding_vectors".len())),
            records: 99_999_999,
            bytes: MAX_ENTRY_BYTES,
            sha256: "0".repeat(64),
        };
        let files = serde_json::to_vec_pretty(&vec![file; 1000]).unwrap().len();
        // Pretty printing puts the list one level deeper: two spaces a line.
        let each = files / 1000 + 1 + 2 * 7;
        assert!((each * MAX_ENTRIES + 64 * 1024) as u64 <= MAX_MANIFEST_BYTES);
    }
}

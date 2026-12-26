//! Importing the graph of an archive (spec 042 B-5, FR-001, D-27 to D-33).
//!
//! The graph is derived, so what an archive says of it is only as good as the
//! memories that say the same here. Three rules follow.
//!
//! **A memory this import stored must say it.** A mention points into the text
//! of one, a name is what such a mention points at, and each source that is
//! kept has the literal in its text and mentions the ends of an active edge. A memory that is not here, is erased or
//! held back, or was here before, supports nothing.
//!
//! **What is here is not changed on an archive's word.** A name that is known
//! here means who it means here, by 017's own resolver. An entity that would
//! bring a new name to one of these is left out, and merges are made only
//! between entities this import made. What is left out is read again from the
//! memories, by this instance's own extraction.
//!
//! **An archive speaks for no person.** The extractor of every row says that it
//! came from an archive, and a contradiction is open whatever the archive says
//! became of it.
//!
//! The work goes on from the phases of [`import`](super::import):
//!
//! 5. the entities, by id only: their names wait for something that says them;
//! 6. the mentions;
//! 7. the entities again, now with the names their mentions say;
//! 8. the merges;
//! 9. the edges, with their sources;
//! 10. the contradictions.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek};

use aicortex_graph::entity::{stage_alias, stage_entity, stage_seen};
use aicortex_graph::{
    CONFIDENCE_FLOOR, EntityId, EntityKind, MERGE_RETENTION_SECONDS, MentionRef, NewEntity,
    Predicate, Resolution, derived_id, normalize, resolve,
};
use aicortex_store::{MappedGraph, ReadStore, ScopeId};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use ring::digest::{SHA256, digest};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::export::{hex, int};
use super::import::{
    ImportError, LAST_SECOND, Note, PHASE_DONE, PHASE_ENTITIES, Run, STEP, canonical, place,
};
use super::read::{Position, Verified};
use super::{
    ContradictionRecord, EdgeRecord, EntityMergeRecord, EntityRecord, Kind, MentionRecord,
};
use crate::sources::vault::wiki_links;

const PHASE_MENTIONS: u32 = PHASE_ENTITIES + 1;
const PHASE_NAMES: u32 = PHASE_ENTITIES + 2;
const PHASE_MERGES: u32 = PHASE_ENTITIES + 3;
const PHASE_EDGES: u32 = PHASE_ENTITIES + 4;
const PHASE_CONTRADICTIONS: u32 = PHASE_ENTITIES + 5;

/// The longest name or literal, in bytes.
const MAX_NAME_BYTES: usize = 512;

/// The most names one entity is mentioned by.
const MAX_NAMES: usize = 256;

/// The most mentions one memory has, as 017's worker keeps.
const MAX_MENTIONS: i64 = aicortex_graph::worker::MAX_MENTIONS as i64;

/// The most mentions of a surviving entity looked at for the names of one that
/// was merged into it.
const MAX_LENT: i64 = 1000;

/// The most sources one edge keeps.
const MAX_SOURCES: usize = 4096;

/// The most contradictions one new edge is recorded in by itself. The archive's
/// own records add the rest of what it knew.
const MAX_DISAGREEING: i64 = 100;

/// What marks the extractor of a row that came from an archive.
const EXTRACTOR: &str = "archive:";

/// Reads through the leader, for 017's resolver: an import must see what it
/// just committed.
struct Leader<'a>(&'a StoreHandle);

impl ReadStore for Leader<'_> {
    async fn query<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        values: Vec<Value>,
    ) -> Result<Vec<T>, Error> {
        self.0.query_consistent(sql, values).await
    }

    async fn query_consistent<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        values: Vec<Value>,
    ) -> Result<Vec<T>, Error> {
        self.0.query_consistent(sql, values).await
    }
}

/// An original id of the graph. The format lets it be any text, so only one of
/// a form that can say nothing is kept; of another, a digest.
struct Original {
    key: String,
    /// What a report calls the record: the id, or its place.
    record: String,
}

impl Original {
    fn new(id: &str, at: Position) -> Self {
        let key = key(id);
        let record = if key == id { key.clone() } else { place(at) };
        Self { key, record }
    }
}

fn key(id: &str) -> String {
    let own = |id: &str| {
        id.split_at_checked(4).is_some_and(|(prefix, rest)| {
            ["ent-", "edg-", "mrg-"].contains(&prefix)
                && rest.len() == 32
                && rest
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    };
    let pair = |id: &str| {
        let (a, b) = id.strip_prefix("ctd-")?.split_at_checked(36)?;
        Some(own(a) && b.strip_prefix('-').is_some_and(own))
    };
    if own(id) || pair(id) == Some(true) || canonical(id).as_deref() == Some(id) {
        id.to_owned()
    } else {
        format!("sha256:{}", hex(digest(&SHA256, id.as_bytes()).as_ref()))
    }
}

/// The extractor as it is stored. A name that is not one word could say
/// anything, and is shown outside the frame of stored content.
fn extractor(name: &str) -> String {
    let name = name.strip_prefix(EXTRACTOR).unwrap_or(name);
    let word = (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
    format!("{EXTRACTOR}{}", if word { name } else { "unnamed" })
}

/// The name a mention's words give an entity of `kind`: themselves, or for a
/// concept, which alone is named by a link (017 B-11), what a wiki link links
/// to (031 B-5).
fn name_of(kind: EntityKind, surface: &str) -> Option<String> {
    let link = wiki_links(surface).into_iter().find(|(_, start, end)| {
        kind == EntityKind::Concept && (*start, *end) == (0, surface.len())
    });
    let name = link.map_or_else(|| surface.to_owned(), |(target, _, _)| target);
    (!normalize(&name).is_empty()).then_some(name)
}

fn confident(permille: u32) -> bool {
    (u32::from(CONFIDENCE_FLOOR)..=1000).contains(&permille)
}

#[derive(Deserialize)]
struct SaidRow {
    surface: String,
    first: u64,
    last: u64,
}

#[derive(Deserialize)]
struct IdRow {
    id: String,
}

/// What the mentions of an entity say, first said first.
const SAID_SQL: &str = "SELECT surface, MIN(created) AS first, MAX(created) AS last FROM (
        SELECT CAST(substr(CAST(json_extract(m.record, '$.body.text') AS BLOB),
                x.byte_start + 1, x.byte_end - x.byte_start) AS TEXT) AS surface,
            m.created AS created
        FROM (SELECT * FROM mention WHERE scope_id = ?1 AND entity_id = ?2
            ORDER BY memory_id, byte_start LIMIT ?3) x
        JOIN memory m ON m.scope_id = x.scope_id AND m.id = x.memory_id
        WHERE m.status NOT IN ('erased', 'quarantined'))
    GROUP BY surface ORDER BY first, surface LIMIT ?4";

/// 017 B-10, as its worker applies it to a new edge `?2`, against one edge or
/// all.
const DISAGREE_SQL: &str = "INSERT INTO contradiction
        (contradiction_id, scope_id, edge_a, edge_b, subject, predicate, detected)
    SELECT 'ctd-' || MIN(n.edge_id, o.edge_id) || '-' || MAX(n.edge_id, o.edge_id),
        n.scope_id, MIN(n.edge_id, o.edge_id), MAX(n.edge_id, o.edge_id), n.subject,
        n.predicate, ?3
    FROM edge n
    LEFT JOIN entity s ON s.scope_id = n.scope_id AND s.entity_id = n.subject
    LEFT JOIN entity t ON t.scope_id = n.scope_id AND t.entity_id = n.object_entity
    JOIN edge o ON o.scope_id = n.scope_id AND o.predicate = n.predicate
        AND o.edge_id <> n.edge_id AND o.status = 'active'
        AND o.subject IN (SELECT COALESCE(s.merged_into, n.subject) UNION ALL
            SELECT m.entity_id FROM entity m WHERE m.scope_id = n.scope_id
                AND m.merged_into = COALESCE(s.merged_into, n.subject))
    LEFT JOIN entity u ON u.scope_id = o.scope_id AND u.entity_id = o.object_entity
    WHERE n.scope_id = ?1 AND n.edge_id = ?2 AND n.status = 'active'
        AND (?4 = '' OR o.edge_id = ?4)
        AND (COALESCE(u.merged_into, o.object_entity, '')
                <> COALESCE(t.merged_into, n.object_entity, '')
            OR COALESCE(o.object_literal, '') <> COALESCE(n.object_literal, ''))
        AND COALESCE(o.valid_until, 9223372036854775807) > n.valid_from
        AND COALESCE(n.valid_until, 9223372036854775807) > o.valid_from
    ORDER BY o.edge_id LIMIT ?5 ON CONFLICT DO NOTHING";

/// What is needed of a mention.
struct Mention {
    memory: String,
    entity: String,
    start: u32,
    length: u32,
    confidence: u32,
    extractor: String,
    version: u32,
}

impl Mention {
    fn new(record: &MentionRecord) -> Result<Self, Note> {
        let start = u32::try_from(record.start).map_err(|_| Note::Malformed)?;
        let end = u32::try_from(record.end).map_err(|_| Note::Malformed)?;
        let length = end.checked_sub(start).filter(|length| *length > 0);
        let length = length
            .filter(|_| confident(record.confidence))
            .ok_or(Note::Malformed)?;
        if length as usize > MAX_NAME_BYTES {
            return Err(Note::OverLimit);
        }
        Ok(Self {
            memory: canonical(&record.memory_id).ok_or(Note::Malformed)?,
            entity: key(&record.entity_id),
            start,
            length,
            confidence: record.confidence,
            extractor: extractor(&record.extractor),
            version: record.extractor_version,
        })
    }
}

/// An entity this import makes, under the names that are said here.
fn new_entity(new: &NewEntity<'_>, last: UnixSeconds, said: &BTreeSet<String>) -> TxnBuilder {
    let mut item = TxnBuilder::new();
    stage_entity(&mut item, new);
    stage_seen(&mut item, new.scope_id, new.id, last);
    for name in said.iter().filter(|name| *name != new.canonical) {
        stage_alias(&mut item, new.scope_id, new.id, name);
    }
    item
}

/// An edge as it is stored.
struct Edge<'a> {
    id: String,
    scope: &'a str,
    subject: &'a str,
    predicate: Predicate,
    entity: Option<&'a str>,
    literal: Option<&'a str>,
    confidence: u32,
    extractor: String,
    version: u32,
    valid_from: u64,
    valid_until: Option<u64>,
    status: &'a str,
    created: u64,
}

impl Edge<'_> {
    fn insert(&self) -> Statement {
        Statement::with_params(
            "INSERT INTO edge (edge_id, scope_id, subject, predicate, object_entity,
                object_literal, confidence, extractor, extractor_version, valid_from,
                valid_until, status, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            vec![
                Value::from(self.id.as_str()),
                Value::from(self.scope),
                Value::from(self.subject),
                Value::from(self.predicate.as_str()),
                Value::from(self.entity.map(str::to_owned)),
                Value::from(self.literal.map(str::to_owned)),
                Value::from(self.confidence),
                Value::from(self.extractor.as_str()),
                Value::from(self.version),
                int(self.valid_from),
                Value::from(self.valid_until.map(int)),
                Value::from(self.status),
                int(self.created),
            ],
        )
    }
}

fn sources(scope: &str, edge: &str, memories: &[String]) -> Result<Statement, Error> {
    let memories = serde_json::to_string(memories)
        .map_err(|error| Error::Integrity(format!("a list of ids does not serialize: {error}")))?;
    Ok(Statement::with_params(
        "INSERT INTO edge_source (scope_id, edge_id, memory_id)
         SELECT ?1, ?2, value FROM json_each(?3) WHERE true ON CONFLICT DO NOTHING",
        vec![Value::from(scope), Value::from(edge), Value::from(memories)],
    ))
}

/// Run one phase over every record of a kind.
macro_rules! phase {
    ($run:ident, $archive:ident, $source:ident, $record:ty, $step:ident) => {
        for item in $archive.records::<$record, _>(&mut *$source, $run.resume()) {
            let (at, record) = item?;
            $run.$step(at, record).await?;
        }
    };
}

impl Run<'_> {
    /// Import the graph, from where the import stands, and finish it.
    pub(super) async fn graph<S: Read + Seek + Send>(
        &mut self,
        archive: &Verified,
        source: &mut S,
    ) -> Result<(), ImportError> {
        while self.at.phase != PHASE_DONE {
            match self.at.phase {
                PHASE_ENTITIES => {
                    phase!(self, archive, source, EntityRecord, register);
                }
                PHASE_MENTIONS => {
                    let mut records = archive
                        .records::<MentionRecord, _>(&mut *source, self.resume())
                        .map(|item| item.map(|(at, record)| (at, Mention::new(&record))));
                    loop {
                        let step: Vec<_> = records
                            .by_ref()
                            .take(STEP as usize)
                            .collect::<Result<_, _>>()?;
                        if step.is_empty() {
                            break;
                        }
                        self.mentions(step).await?;
                    }
                }
                PHASE_NAMES => {
                    phase!(self, archive, source, EntityRecord, entity);
                }
                PHASE_MERGES => {
                    phase!(self, archive, source, EntityMergeRecord, merge);
                    let unjoined = self.repo.note_unjoined(Note::Unresolved.label());
                    self.batch.statements.push(unjoined);
                }
                PHASE_EDGES => phase!(self, archive, source, EdgeRecord, edge),
                PHASE_CONTRADICTIONS => {
                    phase!(self, archive, source, ContradictionRecord, contradiction);
                }
                other => {
                    return Err(Error::Integrity(format!("an import has no phase {other}")).into());
                }
            }
            self.enter(self.at.phase + 1).await?;
        }
        Ok(())
    }

    /// Before an item reads what a memory says: note how many are erased, so
    /// that the transaction holds only if none has been since.
    pub(super) async fn look(&mut self) -> Result<(), Error> {
        if self.batch.statements.is_empty() || self.erasures.is_none() {
            self.erasures = Some(self.repo.erasures(self.store).await?);
        }
        Ok(())
    }

    /// The new id of a record of the archive: the same one if the import has
    /// to do it again.
    fn local(&self, prefix: &str, scope: &ScopeId, key: &str) -> String {
        derived_id(prefix, &[scope.as_str(), "import", self.digest, key])
    }

    /// Whether the archive had a record of this id before.
    async fn repeated(&mut self, kind: Kind, id: &Original) -> Result<bool, ImportError> {
        self.settle(std::slice::from_ref(&id.key)).await?;
        let seen = self.mapped(kind, &[&id.key]).await?;
        Ok(seen.into_iter().any(|seen| seen.is_some()))
    }

    /// What each key became, in order.
    async fn mapped(&self, kind: Kind, keys: &[&str]) -> Result<Vec<Option<MappedGraph>>, Error> {
        let ids: Vec<String> = keys.iter().map(|key| (*key).to_owned()).collect();
        let found = self.repo.graph(self.store, kind.label(), &ids).await?;
        Ok(ids.iter().map(|id| found.get(id).cloned()).collect())
    }

    /// Why memories that are named do not support what names them.
    async fn unsupported(&self, memories: &[String]) -> Result<Note, Error> {
        let erased = self.repo.any_erased(self.store, memories).await?;
        Ok(if erased {
            Note::ErasedHere
        } else {
            Note::Unsupported
        })
    }

    // ---- phase 5: the entities, by id ----

    async fn register(&mut self, at: Position, record: EntityRecord) -> Result<(), ImportError> {
        const KIND: Kind = Kind::Entities;
        let id = Original::new(&record.id, at);
        if self.repeated(KIND, &id).await? {
            return self.only(at, KIND, &place(at), Note::Duplicate).await;
        }
        if EntityKind::parse(&record.kind).is_none() {
            return self.only(at, KIND, &id.record, Note::Malformed).await;
        }
        let mapped = MappedGraph {
            local: self.local("ent", &ScopeId::of(self.scope), &id.key),
            created: false,
            awaits: None,
        };
        let mut item = TxnBuilder::new();
        self.repo
            .stage_graph(&mut item, KIND.label(), &id.key, &mapped, false);
        self.stage(at, item, vec![id.key]).await
    }

    // ---- phase 6: the mentions ----

    /// Up to [`STEP`] mentions, which are many and small, with one read of
    /// their entities and one of their words.
    async fn mentions(
        &mut self,
        step: Vec<(Position, Result<Mention, Note>)>,
    ) -> Result<(), ImportError> {
        const KIND: Kind = Kind::Mentions;
        let good = || step.iter().filter_map(|(_, mention)| mention.as_ref().ok());
        let ids: Vec<String> = good().map(|mention| mention.entity.clone()).collect();
        let ranges: Vec<_> = good()
            .map(|mention| (mention.memory.as_str(), mention.start, mention.length))
            .collect();
        let entities = self.repo.graph(self.store, Kind::Entities.label(), &ids);
        let entities = entities.await?;
        self.look().await?;
        let surfaces = self.repo.surfaces(self.store, &ranges).await?;
        let mut without: BTreeMap<String, Note> = BTreeMap::new();
        for (place, mention) in (0..).zip(good()) {
            if !surfaces.contains_key(&place) && !without.contains_key(&mention.memory) {
                let note = self.unsupported(std::slice::from_ref(&mention.memory));
                without.insert(mention.memory.clone(), note.await?);
            }
        }
        let mut index = 0..;
        for (at, mention) in step {
            let only = place(at);
            let staged = mention.and_then(|mention| {
                let surface = index.next().and_then(|index: u32| surfaces.get(&index));
                let entity = entities.get(&mention.entity).ok_or(Note::Unresolved)?;
                let surface = surface
                    .ok_or_else(|| without.get(&mention.memory).copied())
                    .map_err(|note| note.unwrap_or(Note::Unsupported))?;
                let said = std::str::from_utf8(surface.said.as_ref()).ok();
                let name = said
                    .filter(|said| said.len() == mention.length as usize)
                    .map(normalize)
                    .filter(|name| !name.is_empty())
                    .ok_or(Note::Malformed)?;
                // Folding can make a name longer.
                if name.len() > MAX_NAME_BYTES {
                    return Err(Note::OverLimit);
                }
                Ok(self.mention(&only, &mention, &surface.local, &entity.local))
            });
            match staged {
                Ok(item) => self.stage(at, item, Vec::new()).await?,
                Err(note) => self.only(at, KIND, &only, note).await?,
            }
        }
        Ok(())
    }

    fn mention(&self, only: &str, mention: &Mention, memory: &str, entity: &str) -> TxnBuilder {
        let scope = ScopeId::of(self.scope);
        let (start, end) = (mention.start, mention.start + mention.length);
        let mut item = TxnBuilder::new();
        item.push(Statement::with_params(
            "INSERT INTO mention (scope_id, memory_id, entity_id, byte_start, byte_end,
                confidence, extractor, extractor_version)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 WHERE ?9 > (
                SELECT COUNT(*) FROM mention WHERE scope_id = ?1 AND memory_id = ?2)
             ON CONFLICT DO NOTHING",
            vec![
                Value::from(&scope),
                Value::from(memory),
                Value::from(entity),
                Value::from(start),
                Value::from(end),
                Value::from(mention.confidence),
                Value::from(mention.extractor.as_str()),
                Value::from(mention.version),
                Value::Integer(MAX_MENTIONS),
            ],
        ));
        item.push(Statement::with_params(
            "INSERT OR IGNORE INTO import_note (scope_id, archive, kind, record, note, count)
             SELECT ?1, ?2, ?3, ?4, CASE WHEN EXISTS (SELECT 1 FROM mention WHERE scope_id = ?1
                    AND memory_id = ?5 AND byte_start = ?6 AND byte_end = ?7)
                THEN ?8 ELSE ?9 END, 1 WHERE changes() = 0",
            vec![
                Value::from(&scope),
                Value::from(self.digest),
                Value::from(Kind::Mentions.label()),
                Value::from(only),
                Value::from(memory),
                Value::from(start),
                Value::from(end),
                Value::from(Note::Duplicate.label()),
                Value::from(Note::OverLimit.label()),
            ],
        ));
        item
    }

    // ---- phase 7: the entities, by name ----

    async fn said(&self, entity: &str, mentions: i64) -> Result<Vec<SaidRow>, Error> {
        let most = i64::try_from(MAX_NAMES + 1).unwrap_or(i64::MAX);
        self.store
            .query_consistent(
                SAID_SQL,
                vec![
                    Value::from(&ScopeId::of(self.scope)),
                    Value::from(entity),
                    Value::Integer(mentions),
                    Value::Integer(most),
                ],
            )
            .await
    }

    /// The entities that were here before and that 017's resolver finds for
    /// `names`; `None` stands for a name nobody here has.
    async fn known_as(
        &self,
        scope: &ScopeId,
        kind: EntityKind,
        names: &BTreeSet<String>,
    ) -> Result<BTreeSet<Option<EntityId>>, Error> {
        let mut found = BTreeSet::new();
        for surface in names {
            let mention = MentionRef {
                surface,
                kind,
                context: None,
            };
            let known = match resolve(&Leader(self.store), scope.as_str(), &mention).await? {
                Resolution::Existing { entity, .. } => {
                    let label = Kind::Entities.label();
                    let made = self.repo.made(self.store, label, entity.as_str());
                    (!made.await?).then_some(entity)
                }
                Resolution::New => None,
            };
            found.insert(known);
        }
        Ok(found)
    }

    async fn entity(&mut self, at: Position, record: EntityRecord) -> Result<(), ImportError> {
        const KIND: Kind = Kind::Entities;
        let id = Original::new(&record.id, at);
        let into = record.merged_into.as_deref().map(key);
        let Some(kind) = EntityKind::parse(&record.kind) else {
            return Ok(());
        };
        let mut keys = vec![id.key.clone()];
        keys.extend(into.clone().filter(|into| *into != id.key));
        self.settle(&keys).await?;
        let scope = ScopeId::of(self.scope);
        let local = self.local("ent", &scope, &id.key);
        let mut found = self
            .mapped(KIND, &keys.iter().map(String::as_str).collect::<Vec<_>>())
            .await?
            .into_iter();
        // Only the first record of an id counts, and it is done once.
        let waiting = found.next().flatten();
        if waiting.is_none_or(|waiting| waiting.created || waiting.local != local) {
            return Ok(());
        }
        let survivor = found.next().flatten();

        self.look().await?;
        let own = self.said(&local, -1).await?;
        let mut names: BTreeSet<String> = own
            .iter()
            .filter_map(|row| name_of(kind, &row.surface))
            .collect();
        let named: BTreeSet<&str> = record
            .canonical
            .iter()
            .chain(&record.aliases)
            .map(String::as_str)
            .collect();
        // A mention of a merged entity is recorded on the one it went into.
        if let Some(survivor) = survivor {
            let lent = self.said(&survivor.local, MAX_LENT).await?;
            let lent = lent.iter().filter_map(|row| name_of(kind, &row.surface));
            names.extend(lent.filter(|name| named.contains(name.as_str())));
        }
        let said: BTreeSet<String> = names
            .iter()
            .filter(|name| named.contains(name.as_str()))
            .cloned()
            .collect();
        let canonical = match record
            .canonical
            .as_ref()
            .filter(|name| said.contains(*name))
        {
            Some(name) => Some(name.clone()),
            None if named.is_empty() => own.first().and_then(|row| name_of(kind, &row.surface)),
            None => said.first().cloned(),
        };
        let Some(canonical) = canonical else {
            return self.leave_out(at, id, &local, Note::Unsupported).await;
        };
        if names.len() > MAX_NAMES || own.len() > MAX_NAMES {
            return self.leave_out(at, id, &local, Note::OverLimit).await;
        }
        // What the batch gives a name to is not read yet. What was read above
        // still rests on the count of erasures from before.
        let forms: BTreeSet<String> = names.iter().map(|name| normalize(name)).collect();
        let forms: Vec<String> = forms.into_iter().collect();
        let named_keys = forms
            .iter()
            .map(|form| format!("{}\u{1f}{form}", kind.label()));
        keys.extend(named_keys);
        let erasures = self.erasures;
        self.settle(&keys).await?;
        self.erasures = erasures;
        let others = self.repo.named(self.store, kind.label(), &forms).await?;
        let known = self.known_as(&scope, kind, &names).await?;
        if known.len() > 1 {
            return self.leave_out(at, id, &local, Note::Ambiguous).await;
        }

        let mut mapped = MappedGraph {
            local,
            created: true,
            awaits: into,
        };
        let mut item;
        if let Some(Some(here)) = known.into_iter().next() {
            item = TxnBuilder::new();
            item.push(Statement::with_params(
                "UPDATE mention SET entity_id = ?3 WHERE scope_id = ?1 AND entity_id = ?2",
                vec![
                    Value::from(&scope),
                    Value::from(mapped.local.as_str()),
                    Value::from(here.as_str()),
                ],
            ));
            for name in &said {
                stage_alias(&mut item, scope.as_str(), &here, name);
            }
            let first = own.iter().map(|row| row.first).min();
            let last = own.iter().map(|row| row.last).max();
            for time in first.into_iter().chain(last) {
                stage_seen(&mut item, scope.as_str(), &here, UnixSeconds::new(time));
            }
            mapped.local = here.as_str().to_owned();
            mapped.created = false;
        } else {
            let first = self.past(record.first_seen);
            let last = self.past(record.last_seen).max(first);
            let entity = EntityId::new(mapped.local.as_str());
            let new = NewEntity {
                id: &entity,
                scope_id: scope.as_str(),
                kind,
                canonical: &canonical,
                seen: UnixSeconds::new(first),
                vector: None,
            };
            item = new_entity(&new, UnixSeconds::new(last), &said);
            if (first, last) != (record.first_seen, record.last_seen) {
                self.note(&mut item, KIND, &id.record, Note::TimeAdjusted);
            }
        }
        if said.len() < named.len() {
            self.note(&mut item, KIND, &id.record, Note::Unsupported);
        }
        self.repo
            .stage_graph(&mut item, KIND.label(), &id.key, &mapped, false);
        // First: what the item adds here must not count.
        let mut guarded = TxnBuilder::new();
        guarded.push(self.repo.guard_named(kind.label(), &forms, others)?);
        for statement in item.into_statements() {
            guarded.push(statement);
        }
        self.stage(at, guarded, keys).await
    }

    /// Drop an entity and its mentions. What refers to it no longer resolves.
    async fn leave_out(
        &mut self,
        at: Position,
        id: Original,
        local: &str,
        note: Note,
    ) -> Result<(), ImportError> {
        let mut item = TxnBuilder::new();
        item.push(Statement::with_params(
            "DELETE FROM mention WHERE scope_id = ?1 AND entity_id = ?2",
            vec![Value::from(&ScopeId::of(self.scope)), Value::from(local)],
        ));
        let kind = Kind::Entities;
        self.repo
            .stage_graph_dropped(&mut item, kind.label(), &id.key);
        self.note(&mut item, kind, &id.record, note);
        self.stage(at, item, vec![id.key]).await
    }

    // ---- phase 8: the merges ----

    async fn merge(&mut self, at: Position, record: EntityMergeRecord) -> Result<(), ImportError> {
        const KIND: Kind = Kind::EntityMerges;
        let id = Original::new(&record.id, at);
        if self.repeated(KIND, &id).await? {
            return self.only(at, KIND, &place(at), Note::Duplicate).await;
        }
        let (survivor, absorbed) = (key(&record.survivor), key(&record.absorbed));
        let found = self.mapped(Kind::Entities, &[&survivor, &absorbed]).await?;
        let [Some(into), Some(from)] = found.as_slice() else {
            return self.only(at, KIND, &id.record, Note::Unresolved).await;
        };
        // Both must say the same: the merge, and the entity.
        let standing = record.reversed_at.is_none();
        if survivor == absorbed
            || !(into.created && from.created)
            || (standing && from.awaits.as_ref() != Some(&survivor))
        {
            return self.only(at, KIND, &id.record, Note::Unresolved).await;
        }
        let merged = self.past(record.merged_at);
        let latest = merged.saturating_add(MERGE_RETENTION_SECONDS);
        let retain = record.retain_until.clamp(merged, latest);
        let reversed = record.reversed_at.map(|time| self.past(time).max(merged));
        let scope = ScopeId::of(self.scope);
        let mut item = TxnBuilder::new();
        if standing {
            // As 017's own merge: neither is merged, and what goes has taken
            // in no other, so there is no circle and no chain.
            item.push(Statement::with_params(
                "UPDATE entity SET merged_into = ?3, merged_at = ?4
                 WHERE scope_id = ?1 AND entity_id = ?2 AND merged_into IS NULL
                    AND EXISTS (SELECT 1 FROM entity WHERE scope_id = ?1 AND entity_id = ?3
                        AND merged_into IS NULL)
                    AND NOT EXISTS (SELECT 1 FROM entity WHERE scope_id = ?1
                        AND merged_into = ?2)",
                vec![
                    Value::from(&scope),
                    Value::from(from.local.as_str()),
                    Value::from(into.local.as_str()),
                    int(merged),
                ],
            ));
        }
        let local = self.local("mrg", &scope, &id.key);
        item.push(Statement::with_params(
            "INSERT INTO entity_merge (merge_id, scope_id, survivor, absorbed, merged_at,
                retain_until, reversed_at)
             SELECT ?2, ?1, ?3, ?4, ?5, ?6, ?7 WHERE ?7 IS NOT NULL OR changes() > 0",
            vec![
                Value::from(&scope),
                Value::from(local.as_str()),
                Value::from(into.local.as_str()),
                Value::from(from.local.as_str()),
                int(merged),
                int(retain),
                Value::from(reversed.map(int)),
            ],
        ));
        let mapped = MappedGraph {
            local,
            created: true,
            awaits: None,
        };
        self.repo
            .stage_graph(&mut item, KIND.label(), &id.key, &mapped, true);
        self.repo.stage_note_unchanged(
            &mut item,
            KIND.label(),
            &id.record,
            Note::Unresolved.label(),
        );
        if standing {
            self.repo.stage_joined(&mut item, &absorbed, &id.key);
        }
        if (merged, retain, reversed) != (record.merged_at, record.retain_until, record.reversed_at)
        {
            self.note(&mut item, KIND, &id.record, Note::TimeAdjusted);
        }
        self.stage(at, item, vec![id.key]).await
    }

    // ---- phase 9: the edges ----

    async fn edge(&mut self, at: Position, record: EdgeRecord) -> Result<(), ImportError> {
        const KIND: Kind = Kind::Edges;
        let id = Original::new(&record.id, at);
        // The words of an edge without a source are gone with its sources.
        if record.sources.is_empty() {
            return self.only(at, KIND, &id.record, Note::Unsupported).await;
        }
        let object = (&record.object_entity, &record.object_literal);
        let literal = record.object_literal.as_deref();
        let (Some(predicate), true, "active" | "superseded", (Some(_), None) | (None, Some(_))) = (
            Predicate::parse(&record.predicate),
            confident(record.confidence) && literal.is_none_or(|text| !text.trim().is_empty()),
            record.status.as_str(),
            object,
        ) else {
            return self.only(at, KIND, &id.record, Note::Malformed).await;
        };
        if literal.is_some_and(|text| text.len() > MAX_NAME_BYTES) {
            return self.only(at, KIND, &id.record, Note::OverLimit).await;
        }
        let subject = key(&record.subject);
        let end = record.object_entity.as_deref().map(key);
        let mut keys = vec![subject.as_str()];
        keys.extend(end.as_deref());
        let found: Option<Vec<MappedGraph>> = self
            .mapped(Kind::Entities, &keys)
            .await?
            .into_iter()
            .collect();
        let entities = found.unwrap_or_default();
        let (Some(from), to) = (entities.first(), entities.get(1)) else {
            return self.only(at, KIND, &id.record, Note::Unresolved).await;
        };
        // Two entities of the archive can be one here.
        if to.is_some_and(|to| to.local == from.local) && end.as_ref() != Some(&subject) {
            return self.only(at, KIND, &id.record, Note::Unresolved).await;
        }
        let to = to.map(|to| to.local.as_str());
        let active = record.status == "active";
        let fact = format!(
            "{}\u{1f}{predicate}\u{1f}{}\u{1f}{}",
            from.local,
            to.unwrap_or_default(),
            literal.unwrap_or_default()
        );
        self.settle(std::slice::from_ref(&fact)).await?;
        if self.repeated(KIND, &id).await? {
            return self.only(at, KIND, &place(at), Note::Duplicate).await;
        }

        self.look().await?;
        let named: BTreeSet<String> = record
            .sources
            .iter()
            .filter_map(|id| canonical(id))
            .collect();
        let whole = named.len() == record.sources.len();
        let named: Vec<String> = named.into_iter().collect();
        // 017 makes an edge only from a memory it stores mentions of both ends
        // for. A later version may have replaced those of a superseded edge.
        let mut ends: Vec<&str> = Vec::new();
        if active {
            ends.push(&from.local);
            ends.extend(to);
        }
        let supporters = self.repo.supporters(self.store, &named, literal, &ends);
        let mut kept = supporters.await?;
        let mut item = TxnBuilder::new();
        if !whole || kept.len() < named.len() {
            let note = self.unsupported(&named).await?;
            if kept.is_empty() {
                return self.only(at, KIND, &id.record, note).await;
            }
            self.note(&mut item, KIND, &id.record, note);
        }
        if kept.len() > MAX_SOURCES {
            kept.truncate(MAX_SOURCES);
            self.note(&mut item, KIND, &id.record, Note::OverLimit);
        }
        let scope = ScopeId::of(self.scope);
        let here = if active {
            self.stated(&scope, &from.local, predicate, to, literal)
                .await?
        } else {
            None
        };
        let valid_from = self.past(record.valid_from);
        let edge = Edge {
            id: self.local("edg", &scope, &id.key),
            scope: scope.as_str(),
            subject: &from.local,
            predicate,
            entity: to,
            literal,
            confidence: record.confidence,
            extractor: extractor(&record.extractor),
            version: record.extractor_version.min(self.extractor_version),
            valid_from,
            valid_until: (record.valid_until).map(|until| until.clamp(valid_from, LAST_SECOND)),
            status: &record.status,
            created: self.past(record.created),
        };
        let mapped = MappedGraph {
            created: here.is_none(),
            local: here.unwrap_or_else(|| edge.id.clone()),
            awaits: None,
        };
        if mapped.created {
            item.push(edge.insert());
            if edge.version != record.extractor_version {
                self.note(&mut item, KIND, &id.record, Note::VersionAdjusted);
            }
            if (edge.valid_from, edge.valid_until, edge.created)
                != (record.valid_from, record.valid_until, record.created)
            {
                self.note(&mut item, KIND, &id.record, Note::TimeAdjusted);
            }
        }
        item.push(sources(scope.as_str(), &mapped.local, &kept)?);
        if mapped.created && active {
            item.push(disagreement(&scope, &mapped.local, "", self.now.get()));
        }
        self.repo
            .stage_graph(&mut item, KIND.label(), &id.key, &mapped, false);
        self.stage(at, item, vec![id.key, fact]).await
    }

    /// The active edge that already states a fact, which a scope has once.
    async fn stated(
        &self,
        scope: &ScopeId,
        subject: &str,
        predicate: Predicate,
        entity: Option<&str>,
        literal: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let rows: Vec<IdRow> = self
            .store
            .query_consistent(
                "SELECT edge_id AS id FROM edge WHERE scope_id = ?1 AND subject = ?2
                    AND predicate = ?3 AND status = 'active'
                    AND COALESCE(object_entity, '') = ?4 AND COALESCE(object_literal, '') = ?5",
                vec![
                    Value::from(scope),
                    Value::from(subject),
                    Value::from(predicate.as_str()),
                    Value::from(entity.unwrap_or_default()),
                    Value::from(literal.unwrap_or_default()),
                ],
            )
            .await?;
        Ok(rows.into_iter().next().map(|row| row.id))
    }

    // ---- phase 10: the contradictions ----

    async fn contradiction(
        &mut self,
        at: Position,
        record: ContradictionRecord,
    ) -> Result<(), ImportError> {
        const KIND: Kind = Kind::Contradictions;
        let id = Original::new(&record.id, at);
        // What a person decided is a decision of the source. If the edges
        // still disagree here, a person here is asked.
        if record.status != "open" {
            return self.only(at, KIND, &id.record, Note::Decision).await;
        }
        if self.repeated(KIND, &id).await? {
            return self.only(at, KIND, &place(at), Note::Duplicate).await;
        }
        let pair = [key(&record.edge_a), key(&record.edge_b)];
        let found = self.mapped(Kind::Edges, &[&pair[0], &pair[1]]).await?;
        let [Some(a), Some(b)] = found.as_slice() else {
            return self.only(at, KIND, &id.record, Note::Unresolved).await;
        };
        let scope = ScopeId::of(self.scope);
        let detected = self.past(record.detected);
        let (low, high) = (
            a.local.as_str().min(&b.local),
            a.local.as_str().max(&b.local),
        );
        let local = format!("ctd-{low}-{high}");
        let mut item = TxnBuilder::new();
        item.push(disagreement(&scope, &a.local, &b.local, detected));
        item.push(Statement::with_params(
            "UPDATE contradiction SET detected = CASE ?4 WHEN 1 THEN ?3 ELSE detected END
             WHERE scope_id = ?1 AND contradiction_id = ?2",
            vec![
                Value::from(&scope),
                Value::from(local.as_str()),
                int(detected),
                Value::Integer(i64::from(a.created && b.created)),
            ],
        ));
        let mapped = MappedGraph {
            local,
            created: a.created && b.created,
            awaits: None,
        };
        self.repo
            .stage_graph(&mut item, KIND.label(), &id.key, &mapped, true);
        self.repo.stage_note_unchanged(
            &mut item,
            KIND.label(),
            &id.record,
            Note::Unresolved.label(),
        );
        if detected != record.detected {
            self.note(&mut item, KIND, &id.record, Note::TimeAdjusted);
        }
        self.stage(at, item, vec![id.key]).await
    }
}

fn disagreement(scope: &ScopeId, edge: &str, other: &str, detected: u64) -> Statement {
    Statement::with_params(
        DISAGREE_SQL,
        vec![
            Value::from(scope),
            Value::from(edge),
            int(detected),
            Value::from(other),
            Value::Integer(MAX_DISAGREEING),
        ],
    )
}

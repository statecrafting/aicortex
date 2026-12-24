//! Importing the graph of an archive (spec 042 B-5, FR-001, D-27 to D-33).
//!
//! The graph is derived, so what an archive says of it is only as good as the
//! memories that say the same here. Three rules follow.
//!
//! **A memory this import stored must say it.** A mention points into the text
//! of one, and a name is what such a mention points at. A memory that is not
//! here, is erased or held back, or was here before, supports nothing.
//!
//! **What is here is not changed on an archive's word.** A name that is known
//! here means who it means here, by 017's own resolver. An entity that would
//! bring a new name to one of these is left out, and merges are made only
//! between entities this import made. What is left out is read again from the
//! memories, by this instance's own extraction.
//!
//! **An archive speaks for no person.** The extractor of every row says that it
//! came from an archive.
//!
//! The work goes on from the phases of [`import`](super::import):
//!
//! 5. the entities, by id only: their names wait for something that says them;
//! 6. the mentions;
//! 7. the entities again, now with the names their mentions say;
//! 8. the merges.
//!
//! Edges and contradictions are not imported yet.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek};

use aicortex_graph::entity::{stage_alias, stage_entity, stage_seen};
use aicortex_graph::{
    CONFIDENCE_FLOOR, EntityId, EntityKind, MERGE_RETENTION_SECONDS, MentionRef, NewEntity,
    Resolution, derived_id, normalize, resolve,
};
use aicortex_store::{MappedGraph, ReadStore, ScopeId};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use ring::digest::{SHA256, digest};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::export::{hex, int};
use super::import::{ImportError, Note, PHASE_DONE, PHASE_ENTITIES, Run, STEP, canonical, place};
use super::read::{Position, Verified};
use super::{EntityMergeRecord, EntityRecord, Kind, MentionRecord};
use crate::sources::vault::wiki_links;

const PHASE_MENTIONS: u32 = PHASE_ENTITIES + 1;
const PHASE_NAMES: u32 = PHASE_ENTITIES + 2;
const PHASE_MERGES: u32 = PHASE_ENTITIES + 3;

/// The longest name, in bytes.
const MAX_NAME_BYTES: usize = 512;

/// The most names one entity is mentioned by.
const MAX_NAMES: usize = 256;

/// The most mentions one memory has, as 017's worker keeps.
const MAX_MENTIONS: i64 = aicortex_graph::worker::MAX_MENTIONS as i64;

/// The most mentions of a surviving entity looked at for the names of one that
/// was merged into it.
const MAX_LENT: i64 = 1000;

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
    async fn look(&mut self) -> Result<(), Error> {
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
        self.stage(at, item, keys).await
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
}

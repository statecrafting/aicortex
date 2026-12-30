//! Importing the coordination of an archive (spec 045 B-8, B-11, D-10, D-46).
//!
//! Only the events are read, and each becomes history: what was reported by whoever
//! imports, with the archive's word on it kept beside it. The requests, findings and
//! settlements of the archive are left out, because they say what stood somewhere else.
//!
//! This comes after the rest of an import and can come later than it, when somebody who
//! may write coordination asks for the same archive again. It then goes through all the
//! events, and writes only what is not here yet.

use std::collections::BTreeMap;
use std::io::{Read, Seek};

use aicortex_store::coordination_history::{
    Archived, Claim, HistoryBatch, Placed, erasure_of, history_lease, noted, unnote,
};
use aicortex_store::{ImportPosition, ImportRepo, Sender, from_base64};
use aicortex_types::{CoordinationEvent, CoordinationKind, Scope};
use rahi_store::{StoreHandle, TxnBuilder};
use rahi_types::{Error, UnixSeconds};
use ring::digest::{SHA256, digest};
use serde::Deserialize;

use super::export::hex;
use super::import::{BATCH_BYTES, ImportError, Note, PHASE_DONE, PHASE_HISTORY, place};
use super::read::{Position, Verified};
use super::{ClaimedRecord, CoordinationEventRecord, Kind};

const KIND: &str = Kind::CoordinationEvents.label();
/// About what an event adds to a transaction beside its bytes.
const ROW_BYTES: usize = 4096;
/// The most events of one transaction.
const MAX_EVENTS: usize = 64;
/// How often a transaction is built before the caller is asked to come back.
const MAX_ATTEMPTS: u32 = 5;

/// Whether `archive` has a section that this build reads.
#[must_use]
pub fn has_section(archive: &Verified) -> bool {
    let section = archive.manifest().coordination.as_ref();
    section.is_some_and(|section| section.version.split('.').next() == Some("1"))
}

/// An event as it was read, or why it was not.
type Item = Result<Box<(CoordinationEvent, Vec<u8>, Claim)>, Note>;

/// Import the events of `archive`, whose memories and graph are imported. The caller has
/// decided that `by` may. `after` is the erasure of the scope that a person knew of when
/// they said to import again. After any other one nothing is imported.
///
/// # Errors
///
/// As [`import`](super::import::import).
pub async fn import_coordination<S: Read + Seek + Send>(
    store: &StoreHandle,
    archive: &Verified,
    source: &mut S,
    (scope, by, after): (&Scope, &Sender, Option<&str>),
    now: UnixSeconds,
) -> Result<(), ImportError> {
    let digest = archive.manifest().content_digest.as_str();
    let repo = ImportRepo::new(scope, digest);
    let at = repo.position(store).await?;
    let Some(at) = at.filter(|at| [PHASE_DONE, PHASE_HISTORY].contains(&at.phase)) else {
        return Err(Error::Conflict("the import was overtaken".to_owned()).into());
    };
    // Asked after the position is read: an erasure is on record before it removes
    // anything, and one that begins later removes the position, which every write needs.
    if erasure_of(store, scope).await?.as_deref() != after {
        let since = "the scope was erased since this import was asked for";
        return Err(Error::Conflict(since.to_owned()).into());
    }
    let mut run = Run {
        store,
        repo,
        scope,
        by,
        decides: after.is_some(),
        digest,
        noted: noted(store, scope, digest, KIND).await?,
        at,
        now,
    };
    let from = if at.phase == PHASE_HISTORY {
        Position {
            part: at.part,
            lines: at.line,
        }
    } else {
        Position::default()
    };
    let (mut chunk, mut bytes) = (Vec::new(), 0);
    for item in archive.records::<CoordinationEventRecord, _>(&mut *source, from) {
        let (at, record) = item?;
        let item = read(record);
        let size = ROW_BYTES + item.as_ref().map_or(0, |item| item.1.len());
        if !chunk.is_empty() && (bytes + size > BATCH_BYTES || chunk.len() == MAX_EVENTS) {
            run.write(&chunk).await?;
            chunk.clear();
            bytes = 0;
        }
        bytes += size;
        chunk.push((at, item));
    }
    run.write(&chunk).await?;
    if run.at.phase == PHASE_HISTORY {
        let done = ImportPosition {
            phase: PHASE_DONE,
            ..ImportPosition::default()
        };
        let end = vec![run.repo.guard(run.at), run.repo.advance(done, true, now)];
        store.txn(end).await?;
    }
    Ok(())
}

struct Run<'a> {
    store: &'a StoreHandle,
    repo: ImportRepo,
    scope: &'a Scope,
    by: &'a Sender,
    /// Whether the next event that is stored is the first since a person decided to
    /// import into a scope that was erased.
    decides: bool,
    digest: &'a str,
    /// What was noted of the events, by their places.
    noted: BTreeMap<String, String>,
    at: ImportPosition,
    now: UnixSeconds,
}

impl Run<'_> {
    /// Write what is new of `chunk`, in one transaction or not at all.
    async fn write(&mut self, chunk: &[(Position, Item)]) -> Result<(), ImportError> {
        let lease = self.store.lease(&history_lease(self.scope)).await?;
        let done = self.attempts(chunk).await;
        lease.release().await;
        done
    }

    async fn attempts(&mut self, chunk: &[(Position, Item)]) -> Result<(), ImportError> {
        let Some((through, _)) = chunk.last() else {
            return Ok(());
        };
        let to = ImportPosition {
            phase: PHASE_HISTORY,
            part: through.part,
            line: through.lines,
        };
        let mut tried = 0;
        loop {
            tried += 1;
            let (statements, notes, stores) = self.staged(chunk, to).await?;
            if statements.is_empty() {
                return Ok(());
            }
            let Err(error) = self.store.txn(statements).await else {
                self.at = to;
                self.noted.extend(notes);
                self.decides &= !stores;
                return Ok(());
            };
            if self.repo.position(self.store).await? != Some(self.at) {
                let overtaken = "another import of this archive, or an erasure of the scope, \
                                 overtook this one";
                return Err(Error::Conflict(overtaken.to_owned()).into());
            }
            // A conflict is a scope that was written to since it was read.
            if tried == MAX_ATTEMPTS || !matches!(error, Error::Conflict(_)) {
                return Err(error.into());
            }
        }
    }

    /// The transaction for `chunk`, empty when nothing of it is new; what it notes; and
    /// whether it stores an event.
    async fn staged(
        &self,
        chunk: &[(Position, Item)],
        to: ImportPosition,
    ) -> Result<(Vec<rahi_store::Statement>, BTreeMap<String, String>, bool), Error> {
        let (scope, digest) = (self.scope, self.digest);
        let mut batch = HistoryBatch::open(self.store, scope, self.by, digest, self.now).await?;
        let (mut beside, mut notes) = (TxnBuilder::new(), BTreeMap::new());
        for (at, item) in chunk {
            let at = place(*at);
            let before = self.noted.get(&at).map(String::as_str);
            // It would be refused again, and that is on record.
            if before == Some(Note::Refused.label()) {
                continue;
            }
            let note = match item {
                Err(note) => Some(*note),
                Ok(item) => {
                    let (event, original, claim) = &**item;
                    let sent = Archived {
                        event,
                        original,
                        claim,
                    };
                    match batch.take(sent).await? {
                        Placed::Stored | Placed::Known => None,
                        Placed::Other => Some(Note::Duplicate),
                        Placed::Erased => Some(Note::ErasedHere),
                        Placed::Withheld => Some(Note::Refused),
                        Placed::OverLimit => Some(Note::OverLimit),
                        Placed::Unreadable => Some(Note::Malformed),
                    }
                }
            };
            let label = note.map(Note::label);
            if label == before {
                continue;
            }
            if before.is_some() {
                beside.push(unnote(scope, digest, KIND, &at));
            }
            if let Some(label) = label {
                self.repo.stage_note(&mut beside, KIND, &at, label);
                notes.insert(at, label.to_owned());
            }
        }
        let stores = batch.stores();
        if self.decides {
            batch.decide_again()?;
        }
        let mut writes = batch.into_statements()?;
        writes.extend(beside.into_statements());
        if writes.is_empty() {
            return Ok((writes, notes, false));
        }
        let mut statements = vec![self.repo.guard(self.at)];
        statements.append(&mut writes);
        statements.push(self.repo.advance(to, false, self.now));
        Ok((statements, notes, stores))
    }
}

/// The event of a record, from its bytes. What the record says beside them has to be
/// what they say.
fn read(record: CoordinationEventRecord) -> Item {
    #[derive(Deserialize)]
    struct Body {
        event: CoordinationEvent,
    }
    let malformed = |_| Note::Malformed;
    let original = record.original.ok_or(Note::Erased)?;
    let named = [&original.form, &original.encoding, &original.algorithm];
    if named != ["original", "base64", "sha256"] {
        return Err(Note::Malformed);
    }
    let bytes = from_base64(&original.data).ok_or(Note::Malformed)?;
    if hex(digest(&SHA256, &bytes).as_ref()) != original.digest
        || bytes.len() as u64 != original.bytes
    {
        return Err(Note::DigestMismatch);
    }
    let Body { event } = serde_json::from_slice(&bytes).map_err(|_| Note::Malformed)?;
    let (identity, parts) = (event.identity(), event.payload().parts());
    let request = parts.request.as_ref().map(|request| request.id.as_str());
    let told = record.request.as_ref().map(|request| request.id.as_str());
    let agrees = identity.source.as_str() == record.source
        && identity.id.as_str() == record.id
        && parts.kind.label() == record.kind
        && parts.conversation.as_str() == record.conversation
        && request == told
        // Only a store says this, of itself.
        && parts.kind != CoordinationKind::ContentErased;
    if !agrees {
        return Err(Note::Malformed);
    }
    // One that was imported there keeps what its first archive said.
    let said = record.claimed.unwrap_or(ClaimedRecord {
        seq: record.seq,
        by: record.by,
        client: record.client,
        revision: record.request.map(|request| request.revision),
        version: record.version,
        work: record.work,
        recorded: record.recorded,
    });
    let claim = Claim {
        by: said.by,
        client: said.client.unwrap_or_default(),
        seq: said.seq,
        recorded: said.recorded,
        revision: said.revision,
        version: said.version,
        work: said
            .work
            .map(|work| work.parse())
            .transpose()
            .map_err(malformed)?,
    };
    Ok(Box::new((event, bytes, claim)))
}

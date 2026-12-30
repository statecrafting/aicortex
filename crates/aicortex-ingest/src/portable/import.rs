//! Importing an archive (spec 042 B-4, B-5, B-8, D-17 to D-36): its memories
//! here, and its graph in `import_graph.rs`.
//!
//! An archive is a file anyone can edit, and an import must be able to stop
//! anywhere. Both follow from two rules.
//!
//! **Everything goes through the store's own front door.** A memory is judged
//! by the write gate and stored by the lifecycle's capture, as an assertion by
//! an import. What the archive says about actor, trust, and origin is kept
//! beside the capture as a claim and decides nothing. A memory the archive
//! calls quarantined is offered with an origin the gate holds back.
//!
//! **A transaction carries its position.** Each opens by checking that the
//! import still stands where this one left it and closes by moving it, so an
//! import that is called again goes on after the last commit, and a second
//! importer or an erasure of the scope stops this one.
//!
//! Records refer to each other in any order, so the work is in phases:
//!
//! 1. the memories, each under a new id that the mapping records;
//! 2. their provenance, whose references resolve through the whole mapping;
//! 3. supersession, for the same reason. Until then a superseded memory is
//!    stored as expired, so recall never sees it as current;
//! 4. the lifecycle events, of which only the references to the source's
//!    ledger matter: the store derives the others from the states.
//!
//! The phases of the graph follow. Vectors and typed claims are left out, and
//! the report counts them (D-40).
//!
//! No error or report repeats what a record says. A record is named by its
//! original id, which has a form that can say nothing or is not shown, or by
//! `part:line`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{Read, Seek};

use aicortex_gate::{
    Candidate, Gate, KIND_QUARANTINE, KIND_REFUSE, Origin as Channel, Reason, Verdict,
};
use aicortex_store::curation_tables::CURATORS;
use aicortex_store::{
    Authority, CASCADE_TOO_LARGE, ClaimedCapture, Counters, DecisionOutbox, Eraser, ImportPosition,
    ImportRepo, MemoryRepo, ReasonCode, ScopeId, fingerprint,
};
use aicortex_types::{
    Actor, ActorId, ConversationId, ConversationRef, ExtractorVersion, Importance, MediaDigest,
    MediaRef, MemoryBody, MemoryId, MemoryKind, MemoryParts, Provenance, Scope, SourceRef,
    SourceSpan, SourceSystem, Status, TrustClass,
};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Serialize;
use serde_json::{Value as Json, json};

use super::read::{Position, ReadError, Verified};
use super::{Kind, LifecycleRecord, MemoryRecord, ProvenanceRecord};
use crate::drive::{
    MAX_BATCH_BYTES, PendingDecision, decision, stage_capture, stage_gate_decision,
};

/// The source system of every imported memory. The one the archive names is a
/// claim (D-20).
pub const SOURCE_SYSTEM: &str = "aicortex-archive";

/// The most bytes of statements a transaction takes on, less what each opens
/// and closes with. It is half the bound of a source's run.
pub(super) const BATCH_BYTES: usize = MAX_BATCH_BYTES / 2 - 4096;

/// About what an item adds to the check for erased memories.
const GUARD_BYTES: usize = 128;

/// The largest claim kept for one capture, and the largest list of spans.
const MAX_CLAIM_BYTES: usize = 64 * 1024;

/// The most memories one memory may be derived from.
const MAX_PARENTS: usize = 4096;

/// The last second of the year 9999: no later time is one.
pub(super) const LAST_SECOND: u64 = 253_402_300_799;

/// How many rows one step of phases 3 and 4 looks at.
pub(super) const STEP: u32 = 100;

const PHASE_MEMORIES: u32 = 0;
const PHASE_PROVENANCE: u32 = 1;
const PHASE_STATES: u32 = 2;
const PHASE_LIFECYCLE: u32 = 3;
pub(super) const PHASE_ENTITIES: u32 = 4;
pub(super) const PHASE_DONE: u32 = PHASE_ENTITIES + 6;
/// The coordination section, which comes after all else and may come later (045 D-46).
pub(super) const PHASE_HISTORY: u32 = PHASE_DONE + 1;

macro_rules! notes {
    ($($(#[$meta:meta])* $name:ident => $label:literal,)*) => {
        /// What an import reports about a record.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Note { $($(#[$meta])* $name,)* }

        impl Note {
            /// Every note.
            pub const ALL: &'static [Self] = &[$(Self::$name,)*];

            /// The name the store and a report use.
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$name => $label,)* }
            }
        }
    };
}

notes! {
    /// Erased at the source, so there is nothing to import (B-5).
    Erased => "erased",
    /// Erased in this scope, so it is not brought back (B-5, D-19).
    ErasedHere => "erased_here",
    /// Refused by this instance's gate (B-5).
    Refused => "refused",
    /// Held back by this instance's gate, and not by the source's (B-5).
    Quarantined => "quarantined",
    /// Held back by the gate, and its text was here already. Its title and
    /// media are left out, and the memory here stays as it was.
    HeldMerged => "held_merged",
    /// Refers to a decision in the source's ledger (B-5).
    Decision => "decision",
    /// Its history was cut short at the source (B-5).
    HistoryTruncated => "history_truncated",
    /// Refers to a memory that was not imported, or in a circle. The
    /// reference is left out, and a superseded memory stays expired.
    Unresolved => "unresolved",
    /// Has a time after the import or beyond the calendar, which was moved.
    TimeAdjusted => "time_adjusted",
    /// What the archive claims of its origin was too large to keep.
    ClaimOmitted => "claim_omitted",
    /// Names an extractor or a conversation that is not valid. It is kept as
    /// a claim only.
    OriginInvalid => "origin_invalid",
    /// Names an extractor this cell keeps for its own curators. The memory is
    /// left out (D-43).
    ReservedExtractor => "reserved_extractor",
    /// Has no provenance in the archive.
    NoProvenance => "no_provenance",
    /// A second record of the same thing. The first counts.
    Duplicate => "duplicate",
    /// No memory that this import stored says it, so it, or the part of it
    /// that none says, is left out of the graph (D-27).
    Unsupported => "unsupported",
    /// An entity some of whose names are known here and others are not, or
    /// are of someone else. It is left out (D-29).
    Ambiguous => "ambiguous",
    /// Longer, or more, than an import keeps in the graph (D-32).
    OverLimit => "over_limit",
    /// Claims an extractor newer than this instance's. It is stored with the
    /// version of this instance's own (D-35).
    VersionAdjusted => "version_adjusted",
    /// About a memory the archive does not have.
    UnknownMemory => "unknown_memory",
    /// An event whose bytes are not those that the archive's digest names (045 D-46).
    DigestMismatch => "digest_mismatch",
    /// Not a record this build can import.
    Malformed => "malformed",
}

/// Why an import stopped. What was committed stays, and calling again goes on
/// from there.
#[derive(Debug)]
pub enum ImportError {
    /// The archive could not be read.
    Archive(ReadError),
    /// The store refused, or the import was overtaken.
    Store(Error),
}

impl fmt::Display for ImportError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Archive(error) => error.fmt(out),
            Self::Store(error) => error.fmt(out),
        }
    }
}

impl std::error::Error for ImportError {}

impl From<ReadError> for ImportError {
    fn from(error: ReadError) -> Self {
        Self::Archive(error)
    }
}

impl From<Error> for ImportError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

/// How many records carry a note, and how often it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Noted {
    /// Records.
    pub records: u64,
    /// Occurrences: several decisions can refer to one memory.
    pub occurrences: u64,
}

/// What an import did, as the store has it now. An erasure since the import
/// takes the memory's line out of it. [`ImportRepo::noted`] lists the records
/// of a note by original id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportReport {
    /// The archive's content digest, which names the import.
    pub archive: String,
    /// Memories stored under a new id, whatever their state.
    pub stored: u64,
    /// Memories whose content the scope already had (014 B-2).
    pub merged: u64,
    /// Every note that was made.
    pub notes: BTreeMap<Note, Noted>,
    /// How many records of each kind the archive has that this left out: vectors,
    /// typed claims (D-40) and coordination, whose events are imported apart from
    /// this (045 D-46).
    pub left_out: BTreeMap<Kind, u64>,
}

/// The kinds an import leaves out (D-40).
const LEFT_OUT: [Kind; 8] = [
    Kind::ClaimRelations,
    Kind::ClaimRetractions,
    Kind::Claims,
    Kind::Embeddings,
    Kind::CoordinationSettlements,
    Kind::CoordinationFindings,
    Kind::CoordinationEvents,
    Kind::CoordinationRequests,
];

/// Where an import goes, and on whose authority.
#[derive(Clone, Copy, Debug)]
pub struct Destination<'a> {
    /// The scope. The caller has already decided that the principal may write
    /// to it.
    pub scope: &'a Scope,
    /// Who imports.
    pub principal: &'a Sub,
    /// The version of the extractor this instance runs. No imported edge is
    /// stored with a higher one, so the next version supersedes it as it does
    /// this instance's own edges (D-35, 017 B-7).
    pub extractor_version: u32,
}

/// Import the memories and the graph of `archive` to a destination.
///
/// `source` is a copy of the archive that was verified. An import that was
/// interrupted goes on where it stopped, for this content digest and scope;
/// one that is finished changes nothing and is reported again. Embedding and
/// extraction follow from the work each capture stages (FR-005).
///
/// # Errors
///
/// [`ImportError::Archive`] when the copy cannot be read or is not what was
/// verified; [`ImportError::Store`] with the store's error, or with
/// [`Error::Conflict`] when another import of the archive, or an erasure of
/// the scope, overtook this one.
pub async fn import<S: Read + Seek + Send>(
    store: &StoreHandle,
    gate: &Gate,
    archive: &Verified,
    source: &mut S,
    to: Destination<'_>,
    now: UnixSeconds,
) -> Result<ImportReport, ImportError> {
    let Destination {
        scope,
        principal,
        extractor_version,
    } = to;
    let digest = archive.manifest().content_digest.as_str();
    let repo = ImportRepo::new(scope, digest);
    let at = repo.open(store, principal, now).await?;
    let mut run = Run {
        store,
        gate,
        scope,
        principal,
        extractor_version,
        now,
        digest,
        actor: ActorId::new(format!("import-{digest}")).map_err(invalid)?,
        repo,
        at,
        batch: Batch::default(),
        erasures: None,
        reserved: BTreeSet::new(),
    };
    if run.at.phase == PHASE_MEMORIES {
        // Read first, so that such a memory is never stored.
        for item in archive.records::<ProvenanceRecord, _>(&mut *source, Position::default()) {
            let (_, record) = item?;
            let by = record.origin.extractor.as_ref();
            if by.is_some_and(|by| CURATORS.contains(&by.name.as_str())) {
                run.reserved.extend(canonical(&record.memory_id));
            }
        }
        for item in archive.records::<MemoryRecord, _>(&mut *source, run.resume()) {
            let (position, record) = item?;
            run.memory(position, record).await?;
        }
        run.enter(PHASE_PROVENANCE).await?;
    }
    if run.at.phase == PHASE_PROVENANCE {
        for item in archive.records::<ProvenanceRecord, _>(&mut *source, run.resume()) {
            let (position, record) = item?;
            run.provenance(position, record).await?;
        }
        let unsourced = run.repo.note_unsourced(Note::NoProvenance.label());
        run.batch.statements.push(unsourced);
        run.enter(PHASE_STATES).await?;
    }
    if run.at.phase == PHASE_STATES {
        run.states().await?;
        run.enter(PHASE_LIFECYCLE).await?;
    }
    if run.at.phase == PHASE_LIFECYCLE {
        // Of a record only this is kept: it can be as long as a line may be.
        let mut records = archive
            .records::<LifecycleRecord, _>(&mut *source, run.resume())
            .map(|item| {
                item.map(|(at, record)| {
                    let id = canonical(&record.memory_id);
                    (at, id, record.decision.is_some())
                })
            });
        loop {
            let step: Vec<_> = records
                .by_ref()
                .take(STEP as usize)
                .collect::<Result<_, _>>()?;
            if step.is_empty() {
                break;
            }
            run.lifecycle(step).await?;
        }
        run.enter(PHASE_ENTITIES).await?;
    }
    if run.at.phase != PHASE_HISTORY {
        run.graph(archive, source).await?;
    }
    let mut report = tally(store, &run.repo, digest).await?;
    report.left_out = left_out(archive);
    Ok(report)
}

/// What the store has of an import, without what the archive alone says.
async fn tally(
    store: &StoreHandle,
    repo: &ImportRepo,
    digest: &str,
) -> Result<ImportReport, Error> {
    let totals = repo.totals(store).await?;
    let notes = Note::ALL.iter().filter_map(|note| {
        let (records, occurrences) = *totals.notes.get(note.label())?;
        let noted = Noted {
            records,
            occurrences,
        };
        Some((*note, noted))
    });
    Ok(ImportReport {
        archive: digest.to_owned(),
        stored: totals.stored,
        merged: totals.merged,
        notes: notes.collect(),
        left_out: BTreeMap::new(),
    })
}

/// The import of the archive `digest` into `scope`, as far as it has come, and
/// whether it is finished. `None` when none was begun. Vectors and typed claims
/// are not in it: only the archive says how many there were.
///
/// # Errors
///
/// The store's error.
pub async fn progress(
    store: &StoreHandle,
    scope: &Scope,
    digest: &str,
) -> Result<Option<(ImportReport, bool)>, Error> {
    let repo = ImportRepo::new(scope, digest);
    let Some(at) = repo.position(store).await? else {
        return Ok(None);
    };
    let report = tally(store, &repo, digest).await?;
    Ok(Some((report, at.phase == PHASE_DONE)))
}

/// How many records of each kind an import of `archive` leaves out (D-40).
#[must_use]
pub fn left_out(archive: &Verified) -> BTreeMap<Kind, u64> {
    let counts = &archive.manifest().counts;
    LEFT_OUT
        .into_iter()
        .filter_map(|kind| Some((kind, *counts.get(kind.label())?)))
        .filter(|(_, count)| *count > 0)
        .collect()
}

fn invalid(error: aicortex_types::TypeError) -> ImportError {
    ImportError::Store(Error::Integrity(error.to_string()))
}

/// The one spelling of an original id. Whatever is not a UUID is not an id of
/// the format, and could be anything, so it is not kept or shown.
pub(super) fn canonical(id: &str) -> Option<String> {
    MemoryId::parse(id).ok().map(|id| id.to_string())
}

pub(super) fn place(at: Position) -> String {
    format!("{}:{}", at.part, at.lines)
}

fn text(value: &Json) -> String {
    value.to_string()
}

/// One transaction being built.
#[derive(Default)]
pub(super) struct Batch {
    pub(super) statements: Vec<Statement>,
    bytes: usize,
    through: Position,
    /// What its items read or wrote: an item that touches one of these must be
    /// staged against a store this batch has reached.
    touched: BTreeSet<String>,
    /// The original ids of the memories it stores.
    stores: Vec<String>,
}

/// What a statement adds to the log.
fn bytes(statement: &Statement) -> usize {
    // Four for the kind of a value, and eight for a number or a length.
    let params = statement.params.iter().map(|value| match value {
        Value::Text(text) => 12 + text.len(),
        Value::Blob(blob) => 12 + blob.len(),
        Value::Integer(_) | Value::Real(_) => 12,
        Value::Null => 4,
    });
    16 + statement.sql.len() + params.sum::<usize>()
}

pub(super) struct Run<'a> {
    pub(super) store: &'a StoreHandle,
    gate: &'a Gate,
    pub(super) scope: &'a Scope,
    principal: &'a Sub,
    pub(super) extractor_version: u32,
    pub(super) now: UnixSeconds,
    pub(super) digest: &'a str,
    actor: ActorId,
    pub(super) repo: ImportRepo,
    /// Where the last commit left the import.
    pub(super) at: ImportPosition,
    pub(super) batch: Batch,
    /// How many memories were erased before the first read this batch rests
    /// on, if it holds only while no other is (D-31).
    pub(super) erasures: Option<u32>,
    /// The original ids of the memories that name a reserved extractor.
    reserved: BTreeSet<String>,
}

impl Run<'_> {
    pub(super) const fn resume(&self) -> Position {
        Position {
            part: self.at.part,
            lines: self.at.line,
        }
    }

    /// Commit what is staged and move on to the start of `phase`.
    pub(super) async fn enter(&mut self, phase: u32) -> Result<(), ImportError> {
        if self.batch.statements.is_empty() {
            self.erasures = None;
        }
        let to = ImportPosition {
            phase,
            ..ImportPosition::default()
        };
        self.commit(to).await
    }

    async fn flush(&mut self) -> Result<(), ImportError> {
        if self.batch.statements.is_empty() {
            return Ok(());
        }
        let to = ImportPosition {
            phase: self.at.phase,
            part: self.batch.through.part,
            line: self.batch.through.lines,
        };
        self.commit(to).await
    }

    async fn commit(&mut self, to: ImportPosition) -> Result<(), ImportError> {
        let batch = std::mem::take(&mut self.batch);
        let erasures = self.erasures.take();
        let mut statements = vec![self.repo.guard(self.at)];
        statements.extend(erasures.map(|count| self.repo.guard_erasures(count)));
        if !batch.stores.is_empty() {
            statements.push(self.repo.guard_erased(&batch.stores)?);
        }
        statements.extend(batch.statements);
        statements.push(self.repo.advance(to, to.phase == PHASE_DONE, self.now));
        if let Err(error) = self.store.txn(statements).await {
            if self.repo.position(self.store).await? != Some(self.at) {
                return Err(Error::Conflict(
                    "another import of this archive, or an erasure of the scope, overtook this one"
                        .to_owned(),
                )
                .into());
            }
            if let Some(count) = erasures
                && self.repo.erasures(self.store).await? != count
            {
                return Err(Error::Conflict(
                    "a memory was erased while the import read what names it; import again to go on"
                        .to_owned(),
                )
                .into());
            }
            if matches!(error, Error::Conflict(_)) {
                return Err(Error::Conflict(
                    "what the import had read has changed since; import again to go on".to_owned(),
                )
                .into());
            }
            return Err(error.into());
        }
        self.at = to;
        Ok(())
    }

    /// Commit first if the batch touched any of `keys`.
    pub(super) async fn settle(&mut self, keys: &[String]) -> Result<(), ImportError> {
        if keys.iter().any(|key| self.batch.touched.contains(key)) {
            self.flush().await?;
        }
        Ok(())
    }

    /// Add an item that touches `keys` to the batch, or commit and begin a new
    /// one with it.
    pub(super) async fn stage(
        &mut self,
        through: Position,
        item: TxnBuilder,
        keys: Vec<String>,
    ) -> Result<(), ImportError> {
        let size = GUARD_BYTES + item.statements().iter().map(bytes).sum::<usize>();
        if !self.batch.statements.is_empty() && self.batch.bytes + size > BATCH_BYTES {
            // What this item rests on was read before.
            let erasures = self.erasures;
            self.flush().await?;
            self.erasures = erasures;
        }
        self.batch.bytes += size;
        self.batch.statements.extend(item.into_statements());
        self.batch.through = through;
        self.batch.touched.extend(keys);
        Ok(())
    }

    pub(super) fn note(&self, item: &mut TxnBuilder, kind: Kind, record: &str, note: Note) {
        self.repo
            .stage_note(item, kind.label(), record, note.label());
    }

    /// A record that is only noted.
    pub(super) async fn only(
        &mut self,
        at: Position,
        kind: Kind,
        record: &str,
        note: Note,
    ) -> Result<(), ImportError> {
        let mut item = TxnBuilder::new();
        self.note(&mut item, kind, record, note);
        self.stage(at, item, Vec::new()).await
    }

    /// A time of the past, held to the present.
    pub(super) fn past(&self, time: u64) -> u64 {
        time.min(self.now.get())
    }

    // ---- phase 1: the memories ----

    async fn memory(&mut self, at: Position, record: MemoryRecord) -> Result<(), ImportError> {
        const KIND: Kind = Kind::Memories;
        let Some(id) = canonical(&record.id) else {
            return self.only(at, KIND, &place(at), Note::Malformed).await;
        };
        let mut keys = vec![id.clone()];
        self.settle(&keys).await?;
        let seen = self.repo.seen(self.store, &id).await?;
        if seen.before {
            return self.only(at, KIND, &place(at), Note::Duplicate).await;
        }
        let mut item = TxnBuilder::new();
        if record.status != "erased" && !seen.erased_here && self.reserved.contains(&id) {
            self.note(&mut item, KIND, &id, Note::ReservedExtractor);
            return self.stage(at, item, keys).await;
        }
        if record.history_truncated {
            self.note(&mut item, KIND, &id, Note::HistoryTruncated);
        }
        // Content on an erased record is not looked at.
        let instead = if record.status == "erased" {
            Some(Note::Erased)
        } else if seen.erased_here {
            Some(Note::ErasedHere)
        } else {
            None
        };
        if let Some(note) = instead {
            self.note(&mut item, KIND, &id, note);
            return self.stage(at, item, keys).await;
        }
        let Some((candidate, times)) = self.candidate(&id, &record) else {
            self.note(&mut item, KIND, &id, Note::Malformed);
            return self.stage(at, item, keys).await;
        };
        let verdict = self.gate.evaluate(&candidate);
        aicortex_api::verdicts::count(&verdict);
        let (admitted, held) = match &verdict {
            Verdict::Admit(admitted) => (admitted, None),
            Verdict::Quarantine(admitted, reason) => (admitted, Some(reason)),
            Verdict::Refuse(reason) => {
                self.decide(&mut item, &candidate, (KIND_REFUSE, reason), None)?;
                self.note(&mut item, KIND, &id, Note::Refused);
                return self.stage(at, item, keys).await;
            }
        };
        let print = fingerprint(admitted.memory());
        let holder = MemoryRepo::new()
            .fingerprint_holder(self.store, self.scope, &print)
            .await?
            .map(|id| id.to_string());
        keys.push(print);
        keys.extend(holder);
        self.settle(&keys).await?;

        let (captured, staged) =
            stage_capture(self.store, self.gate, &candidate, admitted, held.is_some()).await?;
        for statement in staged.into_statements() {
            item.push(statement);
        }
        let local = captured.id();
        let superseded = record.status == "superseded" && held.is_none();
        let successor = record.superseded_by.as_deref().and_then(canonical);
        let created = !captured.is_merge();
        self.repo.stage_map(
            &mut item,
            &id,
            local,
            created,
            successor.as_deref().filter(|_| created && superseded),
        );
        let mut claimed = json!({"ordinal": 0, "actor": record.actor, "trust": record.trust});
        if let (Some(moved), Json::Object(claimed)) = (times.moved, &mut claimed) {
            claimed.extend(moved);
            self.note(&mut item, KIND, &id, Note::TimeAdjusted);
        }
        let mut claimed = text(&claimed);
        if claimed.len() > MAX_CLAIM_BYTES {
            claimed = text(&json!({"ordinal": 0, "omitted": true}));
            self.note(&mut item, KIND, &id, Note::ClaimOmitted);
        }
        self.repo.stage_claim(&mut item, local, &claimed);
        // The state is that of a row this import made. One that was here
        // before keeps its own, whatever the archive says.
        if created {
            let ended = held.is_none() && (superseded || record.status == "expired");
            let mut patch = json!({"updated": times.updated});
            if ended {
                patch = json!({"updated": times.updated, "status": {"state": "expired"}});
                let (kind, was) = (admitted.memory().kind, admitted.memory().status);
                let scope = ScopeId::of(self.scope);
                let expired = Status::Expired;
                Counters::adjust(&mut item, &scope, kind, &was, -1);
                Counters::adjust(&mut item, &scope, kind, &expired, 1);
            }
            self.repo.stage_state(
                &mut item,
                local,
                ended.then_some("expired"),
                (
                    UnixSeconds::new(times.updated),
                    times.valid_until.map(UnixSeconds::new),
                ),
                record.origin_erased,
                &text(&patch),
            );
            if superseded && successor.is_none() {
                self.note(&mut item, KIND, &id, Note::Unresolved);
            }
        }
        if held.is_some() && !created {
            self.note(&mut item, KIND, &id, Note::HeldMerged);
        } else if let Some(reason) = held {
            self.decide(
                &mut item,
                &candidate,
                (KIND_QUARANTINE, reason),
                Some(local),
            )?;
            if record.status != "quarantined" {
                self.note(&mut item, KIND, &id, Note::Quarantined);
            }
        }
        self.stage(at, item, keys).await?;
        self.batch.stores.push(id);
        Ok(())
    }

    /// The Decision of a verdict that is not to admit (013 B-9).
    fn decide(
        &self,
        item: &mut TxnBuilder,
        candidate: &Candidate,
        why: (&'static str, &Reason),
        stored: Option<MemoryId>,
    ) -> Result<(), Error> {
        let pending: PendingDecision = stage_gate_decision(
            item,
            self.gate,
            self.scope,
            self.principal,
            candidate,
            why,
            stored,
        )?;
        item.push(DecisionOutbox::stage(
            self.scope,
            &decision(&pending),
            self.now,
        )?);
        Ok(())
    }

    /// The record as a candidate, and its times; `None` when it is not a
    /// memory this build can hold.
    fn candidate(&self, id: &str, record: &MemoryRecord) -> Option<(Candidate, Times)> {
        // A state the format does not have yet is no reason to guess one.
        let channel = match record.status.as_str() {
            "active" | "superseded" | "expired" => Channel::RegisteredAdapter,
            "quarantined" => Channel::Asserted,
            _ => return None,
        };
        let times = self.times(record);
        let mut body = MemoryBody::text(record.text.clone()?);
        body.title.clone_from(&record.title);
        for media in record.media.iter().flatten() {
            let digest = MediaDigest::parse(media.digest.as_str()).ok()?;
            let mut held = MediaRef::new(digest, media.media_type.as_str()).ok()?;
            held.bytes = media.bytes;
            body.media.push(held);
        }
        let created = UnixSeconds::new(times.created);
        let importance = match &record.importance {
            Some(held) => Importance::new(
                held.base,
                UnixSeconds::new(self.past(held.last_used)),
                held.uses,
            ),
            None => Importance::at(created),
        };
        let source = SourceRef::new(SourceSystem::new(SOURCE_SYSTEM).ok()?)
            .with_external_id(id)
            .with_locator(self.digest);
        let parts = MemoryParts {
            id: MemoryId::now_v7(),
            scope: self.scope.clone(),
            kind: record.kind.parse::<MemoryKind>().ok()?,
            body,
            actor: Actor::import(self.actor.clone()),
            provenance: Provenance::captured(source, created, self.now),
            trust: TrustClass::Assertion,
            importance: importance.ok()?,
            created,
        };
        Some((Candidate::new(parts, channel), times))
    }

    /// The times of a memory, made possible (D-24).
    fn times(&self, record: &MemoryRecord) -> Times {
        let created = self.past(record.created);
        let updated = self.past(record.updated).max(created);
        let valid_until = record.valid_until.map(|until| until.min(LAST_SECOND));
        let last_used = record.importance.as_ref().map(|held| held.last_used);
        let moved = (created, updated, valid_until)
            != (record.created, record.updated, record.valid_until)
            || last_used.is_some_and(|used| used != self.past(used));
        let claimed = moved.then(|| {
            [
                ("created", Some(record.created)),
                ("updated", Some(record.updated)),
                ("valid_until", record.valid_until),
                ("last_used", last_used),
            ]
            .into_iter()
            .filter_map(|(name, time)| Some((name.to_owned(), Json::from(time?))))
            .collect()
        });
        Times {
            created,
            updated,
            valid_until,
            moved: claimed,
        }
    }

    // ---- phase 2: provenance ----

    async fn provenance(
        &mut self,
        at: Position,
        record: ProvenanceRecord,
    ) -> Result<(), ImportError> {
        const KIND: Kind = Kind::Provenance;
        let Some(id) = canonical(&record.memory_id) else {
            return self.only(at, KIND, &place(at), Note::Malformed).await;
        };
        let mut origin = record.origin;
        let mut parents: Vec<String> = Vec::new();
        let mut named = BTreeSet::new();
        let mut unresolved = 0_u32;
        // Named, but not kept as a reference: `over` are parents.
        let (mut over, mut dropped) = (Vec::new(), Vec::new());
        for parent in origin.derived_from.take().unwrap_or_default() {
            match canonical(&parent) {
                Some(parent) if named.contains(&parent) => {}
                Some(parent) if parents.len() < MAX_PARENTS => {
                    named.insert(parent.clone());
                    parents.push(parent);
                }
                Some(parent) => over.push(parent),
                None => unresolved += 1,
            }
        }
        let mut spans = origin.spans.take().unwrap_or_default();
        let oversized = spans.iter().map(|span| text(span).len()).sum::<usize>() > MAX_CLAIM_BYTES;
        if oversized {
            dropped.extend(spans.drain(..).filter_map(|span| span_source(&span)));
        }
        let mut wanted: BTreeSet<String> = spans.iter().filter_map(span_source).collect();
        wanted.extend(parents.iter().cloned());
        wanted.insert(id.clone());
        let wanted: Vec<String> = wanted.into_iter().collect();
        let keys = vec![format!("{id}/{}", record.ordinal)];
        self.settle(&keys).await?;
        if wanted.len() > 1 || !over.is_empty() || !dropped.is_empty() {
            // What is read of the origins holds only while none is erased.
            self.look().await?;
        }
        let found = self.repo.resolve(self.store, &wanted).await?;
        let Some(mapped) = found.get(&id) else {
            let known = self.repo.known(self.store, std::slice::from_ref(&id));
            return if known.await?.is_empty() {
                self.only(at, KIND, &place(at), Note::UnknownMemory).await
            } else {
                Ok(())
            };
        };
        let local = mapped.local;
        let kept = self
            .repo
            .has_capture(self.store, local, &id, record.ordinal);
        if kept.await? {
            return self.only(at, KIND, &place(at), Note::Duplicate).await;
        }

        let first = record.ordinal == 0;
        // Only the first capture says what a memory was made from, and only a
        // memory this import made takes its word for it.
        let made = first && mapped.created;
        if made {
            over.extend(parents.iter().cloned());
            if let Some(cause) = self.repo.cascaded_by(self.store, &over).await? {
                return self.withdraw(at, &id, local, cause).await;
            }
            over.truncate(over.len() - parents.len());
        }
        dropped.append(&mut over);

        let mut item = TxnBuilder::new();
        // Without the ids of other memories, which the live provenance has.
        let mut claimed = serde_json::to_string(&origin).map_err(unserialized)?;
        if claimed.len() > MAX_CLAIM_BYTES || oversized {
            self.repo
                .stage_note_known(&mut item, &id, Note::ClaimOmitted.label());
        }
        if claimed.len() > MAX_CLAIM_BYTES {
            claimed = text(&json!({"omitted": true}));
        }
        if !first {
            claimed = format!(
                "{{\"ordinal\":{},\"provenance\":{claimed}}}",
                record.ordinal
            );
        }
        let captured = self.past(origin.captured_at);
        let ingested = self.past(origin.ingested_at);
        if (captured, ingested) != (origin.captured_at, origin.ingested_at) {
            self.repo
                .stage_note_known(&mut item, &id, Note::TimeAdjusted.label());
        }
        let actor = Actor::import(self.actor.clone());
        let actor = serde_json::to_string(&actor).map_err(unserialized)?;
        let capture = ClaimedCapture {
            local,
            system: SOURCE_SYSTEM,
            actor: &actor,
            original: &id,
            times: (UnixSeconds::new(captured), UnixSeconds::new(ingested)),
            claimed: &claimed,
        };
        if first {
            self.repo.stage_first_capture(&mut item, &capture);
        } else {
            self.repo.stage_later_capture(&mut item, &capture);
        }
        if made {
            let mut live = Provenance::captured(
                SourceRef::new(SourceSystem::new(SOURCE_SYSTEM).map_err(invalid)?),
                UnixSeconds::new(captured),
                self.now,
            );
            let mut missing = Vec::new();
            for parent in parents {
                match found.get(&parent).map(|parent| parent.local) {
                    Some(parent) if parent != local => {
                        if !live.derived_from.contains(&parent) {
                            live.derived_from.push(parent);
                        }
                    }
                    Some(_) => unresolved += 1,
                    None => missing.push(parent),
                }
            }
            for mut span in spans {
                let named = span_source(&span);
                let source = named.as_ref().and_then(|source| found.get(source));
                if let (Some(named), None) = (named.as_ref(), source) {
                    missing.push(named.clone());
                }
                let placed = source.and_then(|source| {
                    span.as_object_mut()?
                        .insert("source".to_owned(), source.local.to_string().into());
                    serde_json::from_value::<SourceSpan>(span).ok()
                });
                match placed {
                    Some(span) => live.spans.push(span),
                    None => unresolved += 1,
                }
            }
            if unresolved > 0 || !missing.is_empty() || !dropped.is_empty() {
                self.repo
                    .stage_note_known(&mut item, &id, Note::Unresolved.label());
            }
            let told = (origin.extractor.is_some(), origin.conversation.is_some());
            live.extractor = origin
                .extractor
                .and_then(|by| ExtractorVersion::new(by.name, by.version).ok());
            live.conversation = origin.conversation.and_then(|turn| {
                ConversationRef::new(ConversationId::new(turn.id).ok()?, turn.turn).ok()
            });
            if told != (live.extractor.is_some(), live.conversation.is_some()) {
                self.repo
                    .stage_note_known(&mut item, &id, Note::OriginInvalid.label());
            }
            let origin_erased = self.repo.any_erased(self.store, &dropped).await?;
            self.repo.stage_provenance(
                &mut item,
                local,
                &live,
                &patch(&live)?,
                &missing,
                origin_erased,
            )?;
        }
        self.stage(at, item, keys).await
    }

    /// Remove a memory this import stored before it knew that a cascading
    /// erasure, of Decision `cause`, had removed what it was made from: a
    /// capture would have been refused (014 D-23). What was derived from it
    /// here goes with it, as it would have with the first erasure (D-36).
    async fn withdraw(
        &mut self,
        at: Position,
        id: &str,
        local: MemoryId,
        cause: String,
    ) -> Result<(), ImportError> {
        // By itself: an erasure can be as large as a transaction may be.
        self.flush().await?;
        self.erasures = Some(self.repo.erasures(self.store).await?);
        let authority = Authority::of(self.principal.clone())
            .because(ReasonCode::CascadedOrigin.label())
            .following(cause);
        let eraser = Eraser::new();
        let prepare = async |cascade| {
            eraser
                .prepare_erase(self.store, self.scope, local, cascade, &authority, self.now)
                .await
        };
        let prepared = match prepare(true).await {
            // More than one cascade reaches: the rest is marked (014 B-8).
            Err(Error::Validation(detail)) if detail.starts_with(CASCADE_TOO_LARGE) => {
                prepare(false).await?
            }
            prepared => prepared?,
        };
        let mut item = TxnBuilder::new();
        Eraser::stage_erase(&mut item, prepared)?;
        self.note(&mut item, Kind::Memories, id, Note::ErasedHere);
        self.stage(at, item, Vec::new()).await?;
        self.flush().await
    }

    // ---- phase 3: supersession ----

    /// Link each memory that waits for its successor. The work is what is left
    /// to do, so a step that did not commit is done again.
    async fn states(&mut self) -> Result<(), ImportError> {
        loop {
            let waiting = self.repo.awaiting(self.store, STEP).await?;
            if waiting.is_empty() {
                return Ok(());
            }
            let successors: Vec<String> = waiting.iter().map(|row| row.2.clone()).collect();
            let found = self.repo.resolve(self.store, &successors).await?;
            let mut item = TxnBuilder::new();
            for (original, local, successor) in &waiting {
                let new = found.get(successor).map(|mapped| mapped.local);
                self.repo
                    .stage_link(&mut item, original, *local, new, Note::Unresolved.label());
            }
            let step = Position {
                part: 0,
                lines: self.at.line.saturating_add(1),
            };
            self.stage(step, item, Vec::new()).await?;
            self.flush().await?;
        }
    }

    // ---- phase 4: what the lifecycle refers to ----

    async fn lifecycle(
        &mut self,
        step: Vec<(Position, Option<String>, bool)>,
    ) -> Result<(), ImportError> {
        const KIND: Kind = Kind::Lifecycle;
        let ids: BTreeSet<String> = step.iter().filter_map(|(_, id, _)| id.clone()).collect();
        let ids: Vec<String> = ids.into_iter().collect();
        let known = self.repo.known(self.store, &ids).await?;
        for (at, id, decided) in step {
            let mut item = TxnBuilder::new();
            match id {
                None => self.note(&mut item, KIND, &place(at), Note::Malformed),
                Some(id) if !known.contains(&id) => {
                    self.note(&mut item, KIND, &place(at), Note::UnknownMemory);
                }
                Some(id) if decided => {
                    self.repo
                        .stage_note_known(&mut item, &id, Note::Decision.label());
                }
                Some(_) => continue,
            }
            self.stage(at, item, Vec::new()).await?;
        }
        Ok(())
    }
}

fn span_source(span: &Json) -> Option<String> {
    span.get("source")?.as_str().and_then(canonical)
}

/// What `live` adds to the record of a memory, for `json_patch`. The source
/// and the time of the import are already right. The fields are in the order
/// of [`Provenance`], and the store appends them in this order: a record is
/// compared as text when it is merged or superseded.
fn patch(live: &Provenance) -> Result<String, Error> {
    #[derive(Serialize)]
    struct Added<'a> {
        captured_at: UnixSeconds,
        #[serde(skip_serializing_if = "<[_]>::is_empty")]
        derived_from: &'a [MemoryId],
        #[serde(skip_serializing_if = "Option::is_none")]
        extractor: Option<&'a ExtractorVersion>,
        #[serde(skip_serializing_if = "<[_]>::is_empty")]
        spans: &'a [SourceSpan],
        #[serde(skip_serializing_if = "Option::is_none")]
        conversation: Option<&'a ConversationRef>,
    }
    let added = serde_json::to_string(&Added {
        captured_at: live.captured_at,
        derived_from: &live.derived_from,
        extractor: live.extractor.as_ref(),
        spans: &live.spans,
        conversation: live.conversation.as_ref(),
    });
    Ok(format!(
        "{{\"provenance\":{}}}",
        added.map_err(unserialized)?
    ))
}

fn unserialized(error: serde_json::Error) -> Error {
    Error::Integrity(format!("a claimed origin does not serialize: {error}"))
}

/// The times of a memory as they are stored.
struct Times {
    created: u64,
    updated: u64,
    valid_until: Option<u64>,
    /// What the archive said, when that is not what is stored.
    moved: Option<serde_json::Map<String, Json>>,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// D-26: the largest origin that is kept fits one transaction by itself.
    #[test]
    fn an_origin_at_every_limit_is_within_the_bound() {
        let at = UnixSeconds::new(1);
        let mut live = Provenance::captured(
            SourceRef::new(SourceSystem::new(SOURCE_SYSTEM).unwrap()),
            at,
            at,
        );
        live.derived_from = (0..MAX_PARENTS).map(|_| MemoryId::now_v7()).collect();
        // As many spans as fit their limit, all of a memory that is not here.
        let id = MemoryId::now_v7().to_string();
        let spans = MAX_CLAIM_BYTES / text(&json!({"source": id})).len();
        let missing = vec![id.clone(); spans];
        let scope = Scope::personal(Sub::new("owner"));
        let repo = ImportRepo::new(&scope, &"a".repeat(64));
        let mut item = TxnBuilder::new();
        let claimed = "x".repeat(MAX_CLAIM_BYTES);
        let import = ActorId::new(format!("import-{}", "a".repeat(64))).unwrap();
        let actor = serde_json::to_string(&Actor::import(import)).unwrap();
        repo.stage_first_capture(
            &mut item,
            &ClaimedCapture {
                local: MemoryId::now_v7(),
                system: SOURCE_SYSTEM,
                actor: &actor,
                original: &id,
                times: (at, at),
                claimed: &claimed,
            },
        );
        let patch = patch(&live).unwrap();
        repo.stage_provenance(&mut item, MemoryId::now_v7(), &live, &patch, &missing, true)
            .unwrap();
        let size: usize = item.statements().iter().map(bytes).sum();
        assert!(size > BATCH_BYTES / 2, "{size}: the limits are reached");
        assert!(size + GUARD_BYTES <= BATCH_BYTES, "{size}");
    }
}

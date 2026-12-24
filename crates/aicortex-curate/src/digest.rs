//! The digest (spec 034 B-6, D-31): what a scope received and changed in a
//! period, as one memory that holds counts and ids and nothing anyone wrote.
//!
//! [`quote`] renders the memories it names when it is read, each inside an
//! envelope of its own, so an erased memory leaves no text here.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use aicortex_gate::{Candidate, Gate, Origin};
use aicortex_recall::{EnvelopeInput, FramedMemories, frame_memories};
use aicortex_store::curation_runs::{
    ActionKind, CurationRun, CurationState, RunAction, RunPlan, SubjectKind,
};
use aicortex_store::curation_tables::{DIGESTER, Position, Worker};
use aicortex_store::{
    Captured, CurationRepo, DecisionOutbox, DecisionRefRepo, Lifecycle, MemoryRepo, RefKind,
    ScopeId,
};
use aicortex_types::{
    Actor, ActorId, ExtractorVersion, Importance, Memory, MemoryBody, MemoryId, MemoryKind,
    MemoryParts, Provenance, Scope, SourceRef, SourceSystem, Status, TrustClass,
};
use rahi_ledger::Decision;
use rahi_store::{Envelope, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Revision, UnixSeconds};
use serde::Deserialize;

use crate::review::{load, sql_seconds};
use crate::worker::{
    Next, Pass, Planned, admit, commit, decision, end_abandoned, finish, lease_key, next_plan,
};

/// The most memories a digest names under one heading. The counts are whole.
pub const NAMED: u32 = 50;

/// The threshold that sets the period, in days, and its default.
pub const PERIOD: (&str, i64) = ("digest_period_days", 7);

const DAY: i64 = 86_400;

/// The scope's memories a digest may speak of: not a digest, and not erased.
const MEMORIES: &str = "FROM memory m
    JOIN provenance p ON p.scope_id = m.scope_id AND p.memory_id = m.id
    WHERE m.scope_id = ?1 AND m.status <> 'erased'
      AND COALESCE(p.extractor_name, '') <> ?4";

/// The headings that select by time, `?2` to before `?3`.
const ARRIVED: &str = "p.ingested_at >= ?2 AND p.ingested_at < ?3";
const CHANGED: &str = "p.ingested_at < ?2 AND m.updated >= ?2 AND m.updated < ?3";
/// Sources of either side of a contradiction found in the period.
const CONTRADICTED: &str = "m.id IN (SELECT s.memory_id FROM contradiction c
    JOIN edge_source s ON s.scope_id = c.scope_id AND s.edge_id IN (c.edge_a, c.edge_b)
    WHERE c.scope_id = ?1 AND c.detected >= ?2 AND c.detected < ?3)";
/// What an open review item is about, alone or in a pair.
const WAITING: &str = "m.id IN (SELECT substr(r.subject, 1, 36) FROM review_item r
      WHERE r.scope_id = ?1 AND r.state = 'open'
    UNION SELECT substr(r.subject, 38) FROM review_item r
      WHERE r.scope_id = ?1 AND r.state = 'open') AND ?2 <= ?3";

#[derive(Deserialize)]
struct CountRow {
    count: u32,
}

#[derive(Deserialize)]
struct NamedRow {
    id: String,
    trust: String,
}

/// One heading: how many there were, and the memories it names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Section {
    /// How many, named or not.
    pub count: u32,
    /// At most [`NAMED`] of them, the oldest first. None is in quarantine.
    pub memories: Vec<MemoryId>,
}

/// What a digest says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Digest {
    /// The first second of the period.
    pub from: u64,
    /// The first second after it.
    pub to: u64,
    /// Memories taken in during the period.
    pub arrived: Section,
    /// Older memories that changed in it.
    pub changed: Section,
    /// Open review items when it was written, and the memories they are about.
    pub waiting: Section,
    /// Contradictions found in it, and the memories they rest on.
    pub contradicted: Section,
}

impl Digest {
    fn sections(&self) -> [(&'static str, &Section); 4] {
        [
            ("arrived", &self.arrived),
            ("changed", &self.changed),
            ("waiting", &self.waiting),
            ("contradicted", &self.contradicted),
        ]
    }

    /// The body of the memory: one line per fact, no text from any memory.
    fn body(&self) -> String {
        let mut text = format!("digest from {} to {}", self.from, self.to);
        for (name, section) in self.sections() {
            let _ = write!(text, "\n{name} {}", section.count);
            for id in &section.memories {
                let _ = write!(text, "\n- {id}");
            }
        }
        text
    }

    /// Read a body [`Self::body`] wrote.
    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines().peekable();
        let (from, to) = lines
            .next()?
            .strip_prefix("digest from ")?
            .split_once(" to ")?;
        let mut digest = Self {
            from: from.parse().ok()?,
            to: to.parse().ok()?,
            ..Self::default()
        };
        for (name, section) in [
            ("arrived ", &mut digest.arrived),
            ("changed ", &mut digest.changed),
            ("waiting ", &mut digest.waiting),
            ("contradicted ", &mut digest.contradicted),
        ] {
            section.count = lines.next()?.strip_prefix(name)?.parse().ok()?;
            while let Some(id) = lines.next_if(|line| line.starts_with("- ")) {
                section
                    .memories
                    .push(MemoryId::parse(id.strip_prefix("- ")?).ok()?);
            }
        }
        lines.next().is_none().then_some(digest)
    }

    /// Every memory it names, once.
    fn named(&self) -> Vec<MemoryId> {
        let named: BTreeSet<MemoryId> = self
            .sections()
            .iter()
            .flat_map(|(_, section)| section.memories.iter().copied())
            .collect();
        named.into_iter().collect()
    }
}

struct Draft {
    plan: RunPlan,
    digest: Digest,
    trust: TrustClass,
}

impl Planned for Draft {
    fn plan(&self) -> &RunPlan {
        &self.plan
    }

    fn is_idle(&self) -> bool {
        self.plan.creations == 0
    }
}

/// Write the digest of the last period that is over at `now`, once.
///
/// # Errors
///
/// [`Error::Conflict`] when another pass took the lease over; the store's
/// error otherwise.
pub async fn digest(store: &StoreHandle, scope: &Scope, now: UnixSeconds) -> Result<Pass, Error> {
    let config = CurationRepo::config(store, scope, Worker::Digest).await?;
    if !config.enabled {
        return Ok(Pass::Off);
    }
    let (name, default) = PERIOD;
    let days = config.thresholds.get(name).copied().unwrap_or(default);
    let days = if days > 0 { days } else { default };
    let lease = store
        .lease(&lease_key(&ScopeId::of(scope), Worker::Digest))
        .await?;
    let result = under_lease(store, scope, days.saturating_mul(DAY), now).await;
    lease.release().await;
    result
}

async fn under_lease(
    store: &StoreHandle,
    scope: &Scope,
    period: i64,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    let worker = Worker::Digest;
    end_abandoned(store, scope, worker, now).await?;
    let next = next_plan(store, scope, worker, 1, now, |_| {
        draft(store, scope, period, now)
    })
    .await?;
    let draft = match next {
        Next::Plan(draft, _) => draft,
        Next::End(pass) => return Ok(pass),
    };
    let units = u32::try_from(draft.digest.named().len()).unwrap_or(u32::MAX);
    let run = match admit(store, scope, &draft.plan, units.max(1), now).await? {
        Ok(run) => run,
        Err(pass) => return Ok(pass),
    };
    let Some(by) = CurationRepo::configured_by(store, scope, worker).await? else {
        return finish(store, scope, &run, CurationState::Failed, false, now).await;
    };
    let decision = decision(scope, &run, &by);
    write(store, scope, &run, &decision, draft, now).await?;
    finish(store, scope, &run, CurationState::Completed, false, now).await
}

/// What the last whole period held. Periods are counted from the epoch, and
/// none reaches back into one that was already told.
async fn draft(
    store: &StoreHandle,
    scope: &Scope,
    period: i64,
    now: UnixSeconds,
) -> Result<Draft, Error> {
    let at = sql_seconds(now)?;
    let to = at.saturating_sub(at.checked_rem(period).unwrap_or_default());
    let told = CurationRepo::position(store, scope, Worker::Digest)
        .await?
        .at;
    let from = to.saturating_sub(period).max(told).max(0);
    let mut draft = Draft {
        plan: RunPlan {
            worker: Worker::Digest,
            retirements: BTreeSet::new(),
            creations: 0,
            partial: false,
            unproven_empty: false,
        },
        digest: Digest::default(),
        trust: TrustClass::Evidence,
    };
    if from >= to {
        return Ok(draft);
    }
    let seconds = |value: i64| u64::try_from(value).unwrap_or_default();
    let span = Span { from, to };
    // B-9: never more than an assertion, and evidence when one of them is.
    let mut asserted = Vec::new();
    let mut section = async |filter: &str| -> Result<Section, Error> {
        let (section, all) = span.section(store, scope, filter).await?;
        asserted.push((section.memories.is_empty(), all));
        Ok(section)
    };
    let mut digest = Digest {
        from: seconds(from),
        to: seconds(to),
        arrived: section(ARRIVED).await?,
        changed: section(CHANGED).await?,
        waiting: section(WAITING).await?,
        contradicted: section(CONTRADICTED).await?,
    };
    let count = |sql: &'static str| span.count(store, scope, sql);
    // These two count what the heading is about, not the memories.
    digest.waiting.count = count(
        "SELECT COUNT(*) AS count FROM review_item
         WHERE scope_id = ?1 AND state = 'open' AND ?2 <= ?3",
    )
    .await?;
    digest.contradicted.count = count(
        "SELECT COUNT(*) AS count FROM contradiction
         WHERE scope_id = ?1 AND detected >= ?2 AND detected < ?3",
    )
    .await?;
    let raised = count(
        "SELECT COUNT(*) AS count FROM review_item
         WHERE scope_id = ?1 AND state = 'open' AND created >= ?2 AND created < ?3",
    )
    .await?;
    if digest.arrived.count > 0
        || digest.changed.count > 0
        || digest.contradicted.count > 0
        || raised > 0
    {
        draft.plan.creations = 1;
    }
    let names_any = asserted.iter().any(|(empty, _)| !empty);
    if names_any && asserted.iter().all(|(_, all)| *all) {
        draft.trust = TrustClass::Assertion;
    }
    draft.digest = digest;
    Ok(draft)
}

/// A period, in the store's seconds.
struct Span {
    from: i64,
    to: i64,
}

impl Span {
    async fn count(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        sql: &'static str,
    ) -> Result<u32, Error> {
        let rows: Vec<CountRow> = store
            .query_consistent(
                sql,
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::Integer(self.from),
                    Value::Integer(self.to),
                ],
            )
            .await?;
        Ok(rows.first().map_or(0, |row| row.count))
    }

    /// The memories `filter` selects, and whether each one named is at least
    /// an assertion.
    async fn section(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        filter: &str,
    ) -> Result<(Section, bool), Error> {
        let mut params = vec![
            Value::from(&ScopeId::of(scope)),
            Value::Integer(self.from),
            Value::Integer(self.to),
            Value::from(DIGESTER),
        ];
        let counted: Vec<CountRow> = store
            .query_consistent(
                format!("SELECT COUNT(*) AS count {MEMORIES} AND {filter}"),
                params.clone(),
            )
            .await?;
        params.push(Value::from(NAMED));
        let rows: Vec<NamedRow> = store
            .query_consistent(
                format!(
                    "SELECT m.id AS id, m.trust AS trust {MEMORIES} AND {filter}
                       AND m.status <> 'quarantined' ORDER BY m.created, m.id
                     LIMIT ?5"
                ),
                params,
            )
            .await?;
        let all = rows
            .iter()
            .all(|row| row.trust != TrustClass::Evidence.label());
        let memories = rows
            .into_iter()
            .map(|row| {
                MemoryId::parse(&row.id)
                    .map_err(|_| Error::Integrity("a memory's id does not parse".to_owned()))
            })
            .collect::<Result<_, _>>()?;
        let count = counted.first().map_or(0, |row| row.count);
        Ok((Section { count, memories }, all))
    }
}

/// Store the digest and that its period is told, in one transaction. A memory
/// it names that was erased meanwhile refuses it, and the next pass starts
/// again.
async fn write(
    store: &StoreHandle,
    scope: &Scope,
    run: &CurationRun,
    decision: &Decision,
    draft: Draft,
    now: UnixSeconds,
) -> Result<(), Error> {
    let invalid = |error: aicortex_types::TypeError| Error::Integrity(error.to_string());
    let to = UnixSeconds::new(draft.digest.to);
    let source = SourceRef::new(SourceSystem::new("aicortex").map_err(invalid)?)
        .with_external_id(run.id.clone());
    let extractor = ExtractorVersion::new(DIGESTER, "1").map_err(invalid)?;
    let candidate = Candidate::new(
        MemoryParts {
            id: MemoryId::now_v7(),
            scope: scope.clone(),
            kind: MemoryKind::Reference,
            body: MemoryBody::text(draft.digest.body()),
            actor: Actor::system(ActorId::new(DIGESTER).map_err(invalid)?),
            provenance: Provenance::captured(source, to, now)
                .derived(draft.digest.named(), extractor),
            trust: draft.trust,
            importance: Importance::at(now).map_err(invalid)?,
            created: now,
        },
        Origin::Authenticated,
    );
    let verdict = Gate::standard().evaluate(&candidate);
    let Some(admitted) = verdict.admitted() else {
        return Err(Error::Integrity("the gate refused a digest".to_owned()));
    };
    let id = admitted.memory().id;
    let work = Envelope::new(
        "memory",
        Some(scope.owner.as_str().to_owned()),
        id.to_string(),
        Revision::new(1),
    );
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    let captured = Lifecycle::new()
        .capture(store, &mut txn, admitted, &work)
        .await?;
    // Somebody's own memory with exactly this text is not this run's to undo.
    if let Captured::Inserted(id) = captured {
        let action = RunAction {
            action: ActionKind::Create,
            subject_kind: SubjectKind::Memory,
            subject: id.to_string(),
            prior: None,
            new: Status::Active.into(),
        };
        CurationRepo::stage_action(&mut txn, scope, &run.id, &action, now)?;
        DecisionRefRepo::stage(
            &mut txn,
            scope,
            id,
            decision.id.as_str(),
            RefKind::Curate,
            now,
        );
    }
    let position = Position {
        at: sql_seconds(to)?,
        id: captured.id().to_string(),
    };
    CurationRepo::stage_position(&mut txn, scope, &run.id, &position)?;
    commit(store, scope, run, txn).await
}

/// Whether `memory` was written by [`digest`].
#[must_use]
pub fn is_digest(memory: &Memory) -> bool {
    memory
        .provenance
        .extractor
        .as_ref()
        .is_some_and(|extractor| extractor.name == DIGESTER)
}

/// The digest `id` of `scope`, and every memory it names in an envelope of its
/// own, as they are now (FR-005). One that was erased or quarantined since has
/// no quote. `None` when the scope holds no such digest. One that expired, as
/// after an undo, is still read here: its owner may want to see what it said.
///
/// # Errors
///
/// [`Error::Integrity`] for a digest that does not read back; the store's
/// error.
pub async fn quote(
    store: &StoreHandle,
    scope: &Scope,
    id: MemoryId,
) -> Result<Option<(Digest, FramedMemories)>, Error> {
    let Some((memory, _)) = load(store, scope, id).await? else {
        return Ok(None);
    };
    if !is_digest(&memory) || matches!(memory.status, Status::Erased | Status::Quarantined) {
        return Ok(None);
    }
    let digest = Digest::parse(&memory.body.text)
        .ok_or_else(|| Error::Integrity(format!("digest {id} does not read back")))?;
    let mut quoted = Vec::new();
    for id in digest.named() {
        if let Some((memory, _)) = load(store, scope, id).await?
            && !matches!(memory.status, Status::Erased | Status::Quarantined)
        {
            quoted.push(memory);
        }
    }
    let ids: Vec<MemoryId> = quoted.iter().map(|memory| memory.id).collect();
    let marked = MemoryRepo::new().origin_erased(store, scope, &ids).await?;
    let framed = frame_memories(
        quoted
            .iter()
            .map(|memory| EnvelopeInput::new(memory, marked.contains(&memory.id))),
    )
    .map_err(|_| Error::Integrity("a quoted memory could not be enveloped".to_owned()))?;
    Ok(Some((digest, framed)))
}

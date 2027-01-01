//! Which findings stand now (spec 045 B-7, D-40).
//!
//! Every finding of a report is kept as a row of its own, and a flag says whether it
//! stands. One that stands alone is what is known about its subject. Several that
//! stand about the same thing are a conflict. [`verdict`] is the whole rule and reads
//! nothing: the same findings in the same order always leave the same ones standing.
//!
//! A row holds the finding itself, so it outlives the report it came with. The schema
//! removes it when its scope or what its request says is erased, and then what it had
//! replaced is decided anew.

use std::collections::{BTreeMap, BTreeSet};

use aicortex_types::coordination_finding::{Admission, Aspect, Finding, UNKNOWN};
use aicortex_types::{EventRef, RequestId, Scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::ScopeId;
use crate::coordination_plans::ask;
use crate::coordination_read::{Read, look_at, visible};
use crate::coordination_repo::{Denial, Desk, Occurrence, Sender, broken, index, read_json};
use crate::scope_repo::seconds_to_sql;

/// The most subjects of one page.
pub const MAX_STANDING: u32 = 100;

/// What the rule looks at in a finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Weighed {
    /// What it is about.
    pub aspect: Aspect,
    /// What it says.
    pub value: String,
    /// When that was seen.
    pub observed: i64,
    /// Whether somebody checked its evidence and let it in.
    pub admitted: bool,
}

/// Which of two findings about the same thing stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The one that was there.
    Earlier,
    /// The one that came.
    Later,
    /// Both, which is a conflict.
    Both,
}

/// Decide between one that stands and one that comes after it.
///
/// Of a value that a commit fixes, two different ones cannot both be right, whenever
/// they were seen. Of any other the one that was seen last stands, except that a
/// finding whose evidence was let in is not replaced by one that nobody checked.
#[must_use]
pub fn verdict(there: &Weighed, comes: &Weighed) -> Verdict {
    let fixed = comes.aspect.is_fixed();
    let last = if comes.observed >= there.observed {
        Verdict::Later
    } else {
        Verdict::Earlier
    };
    if there.value == comes.value {
        return match (there.admitted, comes.admitted) {
            (true, false) => Verdict::Earlier,
            (false, true) => Verdict::Later,
            _ => last,
        };
    }
    let same_time = there.observed == comes.observed;
    if there.value == UNKNOWN || comes.value == UNKNOWN {
        // Unknown contradicts nothing. It is news only of what can change.
        return match (fixed || same_time, there.value == UNKNOWN) {
            (true, true) => Verdict::Later,
            (true, false) => Verdict::Earlier,
            (false, _) => last,
        };
    }
    let checked = match last {
        Verdict::Later => there.admitted && !comes.admitted,
        _ => comes.admitted && !there.admitted,
    };
    if fixed || same_time || checked {
        Verdict::Both
    } else {
        last
    }
}

/// Which findings about one thing stand, given in the order they came, by position.
#[must_use]
pub fn standing(all: &[Weighed]) -> BTreeSet<usize> {
    standing_settled(all, &[])
}

/// As [`standing`], where somebody settled what stood. Each settlement says how many
/// findings had come before it, and which of them it kept. That one alone stands then, or
/// none, and what comes later is weighed against it as against any other.
#[must_use]
pub fn standing_settled(all: &[Weighed], settled: &[(usize, Option<usize>)]) -> BTreeSet<usize> {
    let mut stand: BTreeSet<usize> = BTreeSet::new();
    let settle = |stand: &mut BTreeSet<usize>, at: usize| {
        for (_, kept) in settled.iter().filter(|(before, _)| *before == at) {
            *stand = kept.iter().copied().collect();
        }
    };
    for (at, comes) in all.iter().enumerate() {
        settle(&mut stand, at);
        let against: Vec<_> = stand
            .iter()
            .filter_map(|old| all.get(*old).map(|there| (*old, verdict(there, comes))))
            .collect();
        if against.iter().any(|(_, one)| *one == Verdict::Earlier) {
            continue;
        }
        for (old, one) in against {
            if one == Verdict::Later {
                stand.remove(&old);
            }
        }
        stand.insert(at);
    }
    settle(&mut stand, all.len());
    stand
}

/// A finding as it is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// What was found.
    pub finding: Finding,
    /// Who reported it.
    pub by: Sub,
    /// The client it was reported through, when a token named one.
    pub client: Option<String>,
    /// The run that did, when it named itself.
    pub run: Option<String>,
    /// When it was seen, as its sender says, and never after it was recorded.
    pub observed: UnixSeconds,
    /// The number of its report in the scope.
    pub report: u64,
    /// Whether the bytes of that report were removed since. The finding stands all the same; what
    /// it came with cannot be read any more.
    pub report_removed: bool,
    /// Whether it stands, or another took its place.
    pub stands: bool,
    /// Whether the last one before it, of those that no longer stand and that the
    /// caller sees, came from another sender or another client.
    pub follows_another: bool,
    /// Whether its own sender took it back.
    pub corrected: bool,
    /// The identity of its report, while that is there.
    pub event: Option<EventRef>,
    /// Who settled last what stands about this thing. Nobody is told of a settlement
    /// about a finding that they do not see.
    pub settled: Option<Settled>,
}

/// That somebody decided which of several findings is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    /// Its number in the scope. A finding with a higher one came after it.
    pub seq: u64,
    /// Who decided.
    pub by: Sub,
    /// Through which client.
    pub client: Option<String>,
    /// When.
    pub at: UnixSeconds,
    /// The number of the report whose finding was kept, if one was.
    pub kept: Option<u64>,
    /// Why.
    pub reason: String,
}

/// What is known about one thing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    /// One finding, or several that contradict each other.
    pub findings: Vec<Standing>,
}

impl Known {
    /// Who settled last what stands about it.
    #[must_use]
    pub fn settled(&self) -> Option<&Settled> {
        self.findings.first().and_then(|one| one.settled.as_ref())
    }

    /// Whether there is a conflict among what the caller sees.
    #[must_use]
    pub fn is_conflict(&self) -> bool {
        self.findings.len() > 1
    }
}

/// A row of the table, as far as the rule needs it.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Row {
    pub(crate) seq: i64,
    pub(crate) place: i64,
    about: String,
    value: String,
    observed: i64,
    admitted: i64,
    stands: i64,
    /// Whether what had taken it back goes, so that it counts again.
    #[serde(default)]
    restored: i64,
}

/// Which finding a settlement kept, if any, as far as the rule needs it.
#[derive(Debug, Deserialize)]
struct KeptRow {
    seq: i64,
    about: String,
    finding_seq: Option<i64>,
    finding_place: Option<i64>,
}

/// What a [`KeptRow`] reads of the settlement `s`, of which it groups the rows.
const KEPT: &str = "s.seq, s.about,
     MAX(CASE WHEN s.kept = 1 THEN s.finding_seq END) AS finding_seq,
     MAX(CASE WHEN s.kept = 1 THEN s.finding_place END) AS finding_place";

/// Which of the findings about one thing stand. They are in their order, and so are
/// the settlements; one that kept a finding that is not among them counts for nothing.
fn decided(rows: &[&Row], settled: &[KeptRow]) -> Result<BTreeSet<usize>, Error> {
    let weighed: Vec<Weighed> = rows
        .iter()
        .map(|row| row.weighed())
        .collect::<Result<_, _>>()?;
    let settled: Vec<_> = settled
        .iter()
        .filter_map(|one| {
            let kept = match one.finding_seq.zip(one.finding_place) {
                Some(kept) => Some(rows.iter().position(|row| (row.seq, row.place) == kept)?),
                None => None,
            };
            Some((rows.iter().filter(|row| row.seq < one.seq).count(), kept))
        })
        .collect();
    Ok(standing_settled(&weighed, &settled))
}

/// The rows whose flag `stand` changes, with the new one.
fn changed<'r>(
    rows: &'r [&'r Row],
    stand: &'r BTreeSet<usize>,
) -> impl Iterator<Item = (&'r Row, bool)> {
    let all = rows.iter().enumerate();
    all.map(|(at, row)| (*row, stand.contains(&at)))
        .filter(|(row, stands)| (row.stands == 1) != *stands)
}

impl Row {
    fn weighed(&self) -> Result<Weighed, Error> {
        let (.., aspect, _): About = read_json(&self.about)?;
        Ok(Weighed {
            aspect,
            value: self.value.clone(),
            observed: self.observed,
            admitted: self.admitted == 1,
        })
    }
}

/// What two findings have in common that are about the same thing: the subject's
/// host, repository, object and id, the aspect, and the commit.
type About = (String, String, String, String, Aspect, Option<String>);

pub(crate) fn about(finding: &Finding) -> Result<String, Error> {
    let parts = finding.parts();
    let subject = &parts.subject;
    let about: About = (
        subject.host.clone(),
        subject.repository.clone(),
        subject.object.clone(),
        subject.id.clone(),
        parts.aspect,
        parts.commit.clone(),
    );
    serde_json::to_string(&about).map_err(|_| broken())
}

impl Desk<'_> {
    /// The findings that stand about one thing.
    pub(crate) async fn stand_about(&self, about: &str) -> Result<Vec<Row>, Error> {
        self.rows(
            "SELECT seq, place, about, value, observed, admitted, stands
             FROM coordination_finding INDEXED BY coordination_finding_stands
             WHERE scope_id = ?1 AND about = ?2 AND stands = 1 ORDER BY seq, place",
            vec![Value::from(about)],
        )
        .await
    }

    /// Take back what the sender's own reports `corrects` said about the thing that
    /// `comes` is about, and decide anew. `None` when they said nothing of it.
    async fn stage_correction(
        &self,
        txn: &mut TxnBuilder,
        corrects: &BTreeSet<i64>,
        comes: &Row,
    ) -> Result<Option<bool>, Error> {
        if corrects.is_empty() {
            return Ok(None);
        }
        let of = || vec![Value::from(comes.about.as_str())];
        let rows: Vec<Row> = self
            .rows(
                "SELECT seq, place, about, value, observed, admitted, stands
                 FROM coordination_finding INDEXED BY coordination_finding_about
                 WHERE scope_id = ?1 AND about = ?2 AND withdrawn IS NULL ORDER BY seq, place",
                of(),
            )
            .await?;
        let (back, left): (Vec<&Row>, Vec<&Row>) =
            rows.iter().partition(|row| corrects.contains(&row.seq));
        if back.is_empty() {
            return Ok(None);
        }
        for row in back {
            txn.push(Statement::with_params(
                "UPDATE coordination_finding SET withdrawn = ?4, stands = 0
                 WHERE scope_id = ?1 AND seq = ?2 AND place = ?3",
                vec![
                    Value::from(self.scope),
                    Value::Integer(row.seq),
                    Value::Integer(row.place),
                    Value::Integer(comes.seq),
                ],
            ));
        }
        let settled: Vec<KeptRow> = self
            .rows(
                format!(
                    "SELECT {KEPT} FROM coordination_settlement s
                         INDEXED BY coordination_settlement_about
                     WHERE s.scope_id = ?1 AND s.about = ?2 GROUP BY s.seq, s.about ORDER BY s.seq"
                ),
                of(),
            )
            .await?;
        let mut all = left;
        all.push(comes);
        let stand = decided(&all, &settled)?;
        let stands = stand.contains(&all.len().saturating_sub(1));
        let others = changed(&all, &stand).filter(|(row, _)| row.seq != comes.seq);
        stage_flags(txn, self.scope, others);
        Ok(Some(stands))
    }

    /// Stage the findings of the report that is being recorded, and which stand.
    /// `corrects` are the numbers of the sender's own reports that it corrects.
    pub(crate) async fn stage_findings(
        &self,
        txn: &mut TxnBuilder,
        sent: Occurrence<'_>,
        corrects: &BTreeSet<i64>,
    ) -> Result<(), Error> {
        let parts = sent.event.payload().parts();
        let seq = self.seq()?;
        for (place, finding) in sent.findings.iter().enumerate() {
            let about = about(finding)?;
            let said = finding.parts();
            let admission = said.assessment.as_ref().map(|one| one.admission);
            let comes = Row {
                seq,
                place: index(place)?,
                about,
                value: said.value.clone(),
                // Nobody has seen anything after now.
                observed: seconds_to_sql(parts.observed_at.min(self.now)),
                admitted: i64::from(admission == Some(Admission::Admit)),
                stands: 0,
                restored: 0,
            };
            let stands = match self.stage_correction(txn, corrects, &comes).await? {
                Some(stands) => stands,
                None => self.stage_replaced(txn, &comes).await?,
            };
            txn.push(Statement::with_params(
                "INSERT INTO coordination_finding (scope_id, seq, place, request_id, subject,
                     client, run, about, value, observed, admitted, stands, finding, original)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     (SELECT original FROM coordination_event
                      WHERE scope_id = ?1 AND seq = ?2 AND request_id IS NOT NULL))",
                vec![
                    Value::from(self.scope),
                    Value::Integer(seq),
                    Value::Integer(comes.place),
                    Value::from(parts.request.as_ref().map(|one| one.id.as_str().to_owned())),
                    Value::from(self.sender.subject.as_str()),
                    Value::from(self.client()),
                    Value::from(parts.run.as_ref().map(|run| run.as_str().to_owned())),
                    Value::from(comes.about),
                    Value::from(comes.value),
                    Value::Integer(comes.observed),
                    Value::Integer(comes.admitted),
                    Value::from(stands),
                    Value::from(serde_json::to_string(finding).map_err(|_| broken())?),
                ],
            ));
        }
        Ok(())
    }

    /// Stage which findings the new one takes the place of, and say whether it stands.
    /// Those that stand do so against each other, so only the new one is weighed.
    async fn stage_replaced(&self, txn: &mut TxnBuilder, comes: &Row) -> Result<bool, Error> {
        let rows = self.stand_about(&comes.about).await?;
        let mut replaced = Vec::new();
        for there in &rows {
            match verdict(&there.weighed()?, &comes.weighed()?) {
                Verdict::Earlier => return Ok(false),
                Verdict::Later => replaced.push((there, false)),
                Verdict::Both => {}
            }
        }
        stage_flags(txn, self.scope, replaced.into_iter());
        Ok(true)
    }
}

/// Stage which rows stand.
pub(crate) fn stage_flags<'r>(
    txn: &mut TxnBuilder,
    scope: &ScopeId,
    rows: impl Iterator<Item = (&'r Row, bool)>,
) {
    for (row, stands) in rows {
        txn.push(Statement::with_params(
            "UPDATE coordination_finding SET stands = ?4, withdrawn = NULL
             WHERE scope_id = ?1 AND seq = ?2 AND place = ?3",
            vec![
                Value::from(scope),
                Value::Integer(row.seq),
                Value::Integer(row.place),
                Value::from(stands),
            ],
        ));
    }
}

/// Stage the removal of every finding that came with a request, and let stand what is
/// left as if they had never come. The caller's transaction guards the scope's head.
pub(crate) async fn stage_request_erasure(
    store: &StoreHandle,
    txn: &mut TxnBuilder,
    scope: &ScopeId,
    request: &RequestId,
) -> Result<(), Error> {
    let of = vec![Value::from(scope), Value::from(request.as_str())];
    let left: Vec<Row> = ask(
        store,
        "SELECT seq, place, about, value, observed, admitted, stands,
                 withdrawn IS NOT NULL AS restored
             FROM coordination_finding
             WHERE scope_id = ?1 AND request_id IS NOT ?2 AND about IN (
                 SELECT about FROM coordination_finding
                 WHERE scope_id = ?1 AND request_id = ?2)
                 AND (withdrawn IS NULL OR withdrawn IN (SELECT seq FROM coordination_finding
                     WHERE scope_id = ?1 AND request_id = ?2))
             ORDER BY about, seq, place",
        of.clone(),
    )
    .await?;
    // The schema removes a settlement with any of the findings that it was about.
    let mut settled: Vec<KeptRow> = ask(
        store,
        format!(
            "SELECT {KEPT} FROM coordination_settlement s
                     INDEXED BY coordination_settlement_about
                 WHERE s.scope_id = ?1 AND s.about IN (
                         SELECT about FROM coordination_finding
                         WHERE scope_id = ?1 AND request_id = ?2)
                     AND NOT EXISTS (SELECT 1 FROM coordination_settlement t
                         JOIN coordination_finding f ON f.scope_id = t.scope_id
                             AND f.seq = t.finding_seq AND f.place = t.finding_place
                         WHERE t.scope_id = ?1 AND t.seq = s.seq AND f.request_id = ?2)
                 GROUP BY s.seq, s.about ORDER BY s.seq"
        ),
        of.clone(),
    )
    .await?;
    txn.push(Statement::with_params(
        "DELETE FROM coordination_finding WHERE scope_id = ?1 AND request_id = ?2",
        of,
    ));
    let mut things: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    for row in &left {
        things.entry(&row.about).or_default().push(row);
    }
    for (about, rows) in things {
        let here = settled.extract_if(.., |one| one.about == about);
        let stand = decided(&rows, &here.collect::<Vec<_>>())?;
        let restored = rows.iter().enumerate().filter(|(_, row)| row.restored == 1);
        let restored = restored.map(|(at, row)| (*row, stand.contains(&at)));
        stage_flags(txn, scope, changed(&rows, &stand).chain(restored));
    }
    Ok(())
}

/// Reads what is known.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoordinationFindings;

impl CoordinationFindings {
    /// What stands, of what the caller sees: the findings that came with a request it
    /// sees and its own. `after` skips that many things, and `conflicts` leaves out
    /// those about which only one stands.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project; the store's error;
    /// [`Error::Integrity`] for a row that does not read.
    pub async fn known(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        conflicts: bool,
        after: u32,
        limit: u32,
    ) -> Result<Read<Vec<Known>>, Error> {
        let which = format!(
            "f.stands = 1 AND f.about IN (
                 SELECT f.about FROM coordination_finding f
                 WHERE f.scope_id = ?1 AND f.stands = 1 AND {}
                 GROUP BY f.about HAVING COUNT(*) > ?8
                 ORDER BY f.about LIMIT ?7 OFFSET ?6)",
            seen("f")
        );
        let limit = limit.clamp(1, MAX_STANDING);
        let with = vec![
            Value::from(after),
            Value::from(limit),
            Value::from(conflicts),
        ];
        let which = ("coordination_finding_stands", which.as_str());
        let shown = match read(store, scope, by, which, "LIMIT -1", with).await? {
            Ok(shown) => shown,
            Err(denial) => return Ok(Read::Refused(denial)),
        };
        let known = by_thing(shown)?.into_values();
        Ok(Read::Found(known.collect()))
    }

    /// Everything that was found about what `like` is about, of what the caller sees,
    /// the latest report first: those that stand and those whose place was taken.
    /// `after` skips that many.
    ///
    /// # Errors
    ///
    /// As [`Self::known`].
    pub async fn history(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        like: &Finding,
        after: u32,
        limit: u32,
    ) -> Result<Read<Vec<Standing>>, Error> {
        let limit = limit.clamp(1, MAX_STANDING);
        let with = vec![
            Value::from(after),
            Value::from(limit),
            Value::from(about(like)?),
        ];
        let page = "DESC LIMIT ?7 OFFSET ?6";
        let which = ("coordination_finding_about", "f.about = ?8");
        let found = read(store, scope, by, which, page, with).await?;
        Ok(found.map_or_else(Read::Refused, Read::Found))
    }
}

/// What stands, by what it is about.
pub(crate) fn by_thing(all: Vec<Standing>) -> Result<BTreeMap<String, Known>, Error> {
    let mut things: BTreeMap<String, Known> = BTreeMap::new();
    for one in all {
        let known = things.entry(about(&one.finding)?);
        known
            .or_insert_with(|| Known { findings: vec![] })
            .findings
            .push(one);
    }
    Ok(things)
}

/// The findings of the row `of` that a caller sees: those that came with a request it
/// sees, and its own.
pub(crate) fn seen(of: &str) -> String {
    let request = visible(&format!("{of}.request_id"));
    format!("({request} OR ({of}.subject = ?2 AND {of}.client = ?3))")
}

/// A finding as [`shown`] selects it.
#[derive(Deserialize)]
pub(crate) struct Shown {
    finding: String,
    by: Sub,
    client: String,
    run: Option<String>,
    observed: UnixSeconds,
    report: u64,
    removed: u64,
    stands: u64,
    another: u64,
    corrected: u64,
    event: Option<EventRef>,
    settled: Option<ShownSettled>,
}

#[derive(Deserialize)]
struct ShownSettled {
    seq: u64,
    by: Sub,
    client: String,
    at: UnixSeconds,
    kept: Option<u64>,
    reason: String,
}

impl Shown {
    pub(crate) fn standing(self) -> Result<Standing, Error> {
        Ok(Standing {
            finding: read_json(&self.finding)?,
            by: self.by,
            client: Some(self.client).filter(|client| !client.is_empty()),
            run: self.run,
            observed: self.observed,
            report: self.report,
            report_removed: self.removed == 1,
            stands: self.stands == 1,
            follows_another: self.another == 1,
            corrected: self.corrected == 1,
            event: self.event,
            settled: self.settled.map(|one| Settled {
                seq: one.seq,
                by: one.by,
                client: Some(one.client).filter(|client| !client.is_empty()),
                at: one.at,
                kept: one.kept,
                reason: one.reason,
            }),
        })
    }
}

/// A [`Shown`] of the row `f`, as JSON.
pub(crate) fn shown() -> String {
    format!(
        "json_object('finding', f.finding, 'by', f.subject, 'client', f.client, 'run', f.run,
             'observed', f.observed, 'report', f.seq, 'stands', f.stands,
             'removed', NOT EXISTS (SELECT 1 FROM coordination_event e
                 JOIN coordination_object o
                     ON o.scope_id = e.scope_id AND o.object_id = e.original
                 WHERE e.scope_id = ?1 AND e.seq = f.seq),
             'corrected', f.withdrawn IS NOT NULL,
             'event', json((SELECT json_object('source', e.source, 'id', e.event_id)
                 FROM coordination_event e WHERE e.scope_id = ?1 AND e.seq = f.seq)),
             'settled', json((SELECT json_object('seq', s.seq, 'by', e.subject,
                     'client', e.client, 'at', e.recorded, 'reason', s.reason,
                     'kept', CASE WHEN s.kept = 1 THEN s.finding_seq END)
                 FROM coordination_settlement s INDEXED BY coordination_settlement_about
                 JOIN coordination_event e ON e.scope_id = s.scope_id AND e.seq = s.seq
                 WHERE s.scope_id = ?1 AND s.about = f.about AND NOT EXISTS (
                     SELECT 1 FROM coordination_settlement t JOIN coordination_finding x
                         ON x.scope_id = t.scope_id AND x.seq = t.finding_seq
                             AND x.place = t.finding_place
                     WHERE t.scope_id = ?1 AND t.seq = s.seq
                         AND (NOT {} OR (t.kept = 1 AND x.withdrawn IS NOT NULL)))
                 ORDER BY s.seq DESC, s.kept DESC LIMIT 1)),
             'another', COALESCE((SELECT p.subject <> f.subject OR p.client <> f.client
                 FROM coordination_finding p
                 WHERE p.scope_id = ?1 AND p.about = f.about AND p.stands = 0
                     AND p.withdrawn IS NULL AND {}
                     AND (p.observed, p.seq, p.place) < (f.observed, f.seq, f.place)
                 ORDER BY p.observed DESC, p.seq DESC, p.place DESC LIMIT 1), 0))",
        seen("x"),
        seen("p")
    )
}

/// The findings that a caller sees and `which` selects by `index`, in the order of their
/// reports, which `page` may turn round and cut.
async fn read(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    (index, which): (&str, &str),
    page: &str,
    with: Vec<Value>,
) -> Result<Result<Vec<Standing>, Denial>, Error> {
    let found = format!(
        "SELECT json_group_array({}) FROM (SELECT * FROM coordination_finding f
             INDEXED BY {index} WHERE f.scope_id = ?1 AND {which} AND {}
             ORDER BY f.seq {page}) f",
        shown(),
        seen("f")
    );
    let all: Vec<Shown> = match look_at(store, scope, by, &found, with).await? {
        Ok(found) => read_json(&found.ok_or_else(broken)?)?,
        Err(denial) => return Ok(Err(denial)),
    };
    let all = all.into_iter().map(Shown::standing);
    Ok(Ok(all.collect::<Result<_, _>>()?))
}

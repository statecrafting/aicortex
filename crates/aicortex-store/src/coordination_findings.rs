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
use aicortex_types::{RequestId, Scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::ScopeId;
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
    let mut stand: BTreeSet<usize> = BTreeSet::new();
    for (at, comes) in all.iter().enumerate() {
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
    /// Whether that report was removed since. The finding stands all the same; what
    /// it came with cannot be read any more.
    pub report_removed: bool,
    /// Whether it stands, or another took its place.
    pub stands: bool,
    /// Whether the last one before it, of those that no longer stand and that the
    /// caller sees, came from another sender or another client.
    pub follows_another: bool,
}

/// What is known about one thing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    /// One finding, or several that contradict each other.
    pub findings: Vec<Standing>,
}

impl Known {
    /// Whether there is a conflict among what the caller sees.
    #[must_use]
    pub fn is_conflict(&self) -> bool {
        self.findings.len() > 1
    }
}

/// A row of the table, as far as the rule needs it.
#[derive(Clone, Debug, Deserialize)]
struct Row {
    seq: i64,
    place: i64,
    about: String,
    value: String,
    observed: i64,
    admitted: i64,
    stands: i64,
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
    /// Stage the findings of the report that is being recorded, and which stand.
    pub(crate) async fn stage_findings(
        &self,
        txn: &mut TxnBuilder,
        sent: Occurrence<'_>,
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
                about: about.clone(),
                value: said.value.clone(),
                // Nobody has seen anything after now.
                observed: seconds_to_sql(parts.observed_at.min(self.now)),
                admitted: i64::from(admission == Some(Admission::Admit)),
                stands: 0,
            };
            let mut rows: Vec<Row> = self
                .rows(
                    "SELECT seq, place, about, value, observed, admitted, stands
                     FROM coordination_finding
                     WHERE scope_id = ?1 AND about = ?2 AND stands = 1 ORDER BY seq, place",
                    vec![Value::from(about)],
                )
                .await?;
            // Those that stand do so against each other. Only the new one is weighed.
            let mut stands = true;
            let mut replaced = Vec::new();
            for there in &rows {
                match verdict(&there.weighed()?, &comes.weighed()?) {
                    Verdict::Earlier => stands = false,
                    Verdict::Later => replaced.push((there.seq, there.place)),
                    Verdict::Both => {}
                }
            }
            if stands {
                rows.retain(|there| replaced.contains(&(there.seq, there.place)));
                stage_flags(txn, self.scope, rows.iter().map(|one| (one, false)));
            }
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
}

fn stage_flags<'r>(
    txn: &mut TxnBuilder,
    scope: &ScopeId,
    rows: impl Iterator<Item = (&'r Row, bool)>,
) {
    for (row, stands) in rows {
        txn.push(Statement::with_params(
            "UPDATE coordination_finding SET stands = ?4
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
    let left: Vec<Row> = store
        .query_consistent(
            "SELECT seq, place, about, value, observed, admitted, stands
             FROM coordination_finding
             WHERE scope_id = ?1 AND request_id IS NOT ?2 AND about IN (
                 SELECT about FROM coordination_finding
                 WHERE scope_id = ?1 AND request_id = ?2)
             ORDER BY about, seq, place",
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
    for rows in things.into_values() {
        let weighed: Vec<Weighed> = rows
            .iter()
            .map(|row| row.weighed())
            .collect::<Result<_, _>>()?;
        let stand = standing(&weighed);
        let changed = rows
            .into_iter()
            .enumerate()
            .map(|(at, row)| (row, stand.contains(&at)))
            .filter(|(row, stands)| (row.stands == 1) != *stands);
        stage_flags(txn, scope, changed);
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
        let shown = match read(store, scope, by, &which, "LIMIT -1", with).await? {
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
        let found = read(store, scope, by, "f.about = ?8", page, with).await?;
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
        })
    }
}

/// A [`Shown`] of the row `f`, as JSON.
pub(crate) fn shown() -> String {
    format!(
        "json_object('finding', f.finding, 'by', f.subject, 'client', f.client, 'run', f.run,
             'observed', f.observed, 'report', f.seq, 'stands', f.stands,
             'removed', NOT EXISTS (SELECT 1 FROM coordination_event e
                 WHERE e.scope_id = ?1 AND e.seq = f.seq),
             'another', COALESCE((SELECT p.subject <> f.subject OR p.client <> f.client
                 FROM coordination_finding p
                 WHERE p.scope_id = ?1 AND p.about = f.about AND p.stands = 0 AND {}
                     AND (p.observed, p.seq, p.place) < (f.observed, f.seq, f.place)
                 ORDER BY p.observed DESC, p.seq DESC, p.place DESC LIMIT 1), 0))",
        seen("p")
    )
}

/// The findings that a caller sees and `which` selects, in the order of their
/// reports, which `page` may turn round and cut.
async fn read(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    which: &str,
    page: &str,
    with: Vec<Value>,
) -> Result<Result<Vec<Standing>, Denial>, Error> {
    let found = format!(
        "SELECT json_group_array({}) FROM (SELECT * FROM coordination_finding f
             WHERE f.scope_id = ?1 AND {which} AND {}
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

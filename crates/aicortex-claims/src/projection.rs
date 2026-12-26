//! Deterministic, compute-on-read projection of append-only claim history.

use core::cmp::Ordering;
use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use aicortex_types::{
    AuthorityLevel, Bound, ClaimId, ClaimValue, Precision, RelationKind, RelationTarget, Sourcing,
    SupersessionRule, TimePoint, TimeValue, Zone,
};
use chrono::{Duration, LocalResult, NaiveDate, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};

use crate::asof::{AsOf, TxBound, ValidBound};
use crate::history::{ClaimHistory, ClaimRecord, SlotId, ValidTime};
use crate::policy::{ProjectionPolicy, SUPPORTED_TZDB_VERSION};

/// How confidently a claim covers the requested valid-time bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Certainty {
    /// Every interpretation covers the bound.
    Definite,
    /// At least one widened interpretation covers the bound.
    Possible,
}

/// A candidate retained in a value or conflict state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionCandidate {
    /// Claim id.
    pub claim_id: ClaimId,
    /// Typed value.
    pub value: ClaimValue,
    /// Authority assigned by admission.
    pub authority: AuthorityLevel,
    /// Sourcing class used for the user-versus-supplier rule.
    pub sourcing: Sourcing,
    /// Valid-time coverage.
    pub certainty: Certainty,
    /// Claims this candidate superseded in the requested window.
    pub superseded: Vec<ClaimId>,
    /// Complete provenance retained for egress.
    pub provenance: aicortex_types::Provenance,
    /// Classification retained so egress can delimit hostile content.
    pub hostile_content: bool,
    /// The cited source was erased without cascading the claim.
    pub origin_erased: bool,
}

/// Projected state of one slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "candidates", rename_all = "snake_case")]
pub enum SlotState {
    /// One value, possibly corroborated by several equal claims. Under
    /// [`SupersessionRule::Accumulate`] the values coexist, so the candidates
    /// may differ.
    Value(Vec<ProjectionCandidate>),
    /// Different tied values. No candidate is silently selected.
    Conflicted(Vec<ProjectionCandidate>),
    /// Claims existed by the bound, but every one was retracted.
    Retracted,
    /// No claim covers the requested valid-time bound.
    Absent,
}

/// Which of a claim's own times could not be resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvedTime {
    /// When the claim holds: it could not be placed, so it is no candidate.
    Valid,
    /// When its source said so, used only for ordering: it is a candidate,
    /// not ranked by that time.
    Source,
}

/// A claim one of whose times names no instant, for example a wall time that
/// a forward transition skips or a zone the pinned database does not hold.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnresolvedClaim {
    /// The claim.
    pub claim_id: ClaimId,
    /// Which time.
    pub time: UnresolvedTime,
    /// Why, for a person.
    pub reason: String,
}

/// One slot in canonical identity order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotView {
    /// Scope, subject, predicate, and slot identity.
    pub slot: SlotId,
    /// Projected state, computed without the claims `unresolved` could not
    /// place. When that list is not empty, the state may be incomplete.
    pub state: SlotState,
    /// Unretracted claims of this slot with a time that names no instant, in
    /// canonical order.
    pub unresolved: Vec<UnresolvedClaim>,
}

/// Symmetric contradiction proposal. `left` is always less than `right`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConflictProposal {
    /// First claim in canonical id order.
    pub left: ClaimId,
    /// Second claim in canonical id order.
    pub right: ClaimId,
}

impl ConflictProposal {
    fn new(a: ClaimId, b: ClaimId) -> Self {
        if a <= b {
            Self { left: a, right: b }
        } else {
            Self { left: b, right: a }
        }
    }
}

/// Reproducible projection result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrentView {
    /// Explicit bounds used to compute the view.
    pub as_of: AsOf,
    /// Highest transaction sequence in the supplied history.
    pub history_high_water: u64,
    /// Policy version.
    pub policy_version: String,
    /// Digest of the complete policy document.
    pub policy_digest: String,
    /// Slots in canonical order.
    pub slots: Vec<SlotView>,
    /// Proposed contradictions in canonical pair order.
    pub conflict_proposals: Vec<ConflictProposal>,
    /// Digest of every preceding field.
    pub digest: String,
}

/// Projection refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectionError {
    /// The history is part of a paged read, so a relation or retraction that
    /// decides a winner may be missing.
    PartialHistory,
    /// The policy asks for a time-zone database this build does not contain.
    UnsupportedTimeZoneDatabase(String),
    /// A named zone does not exist in the pinned database.
    UnknownTimeZone(String),
    /// A civil value cannot be represented.
    InvalidTime(String),
    /// The result could not be serialized for its digest.
    Serialization(String),
}

impl fmt::Display for ProjectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PartialHistory => {
                f.write_str("the history is one part of a paged read; merge every page first")
            }
            Self::UnsupportedTimeZoneDatabase(found) => write!(
                f,
                "policy pins time-zone database {found}, build contains {SUPPORTED_TZDB_VERSION}"
            ),
            Self::UnknownTimeZone(zone) => {
                write!(f, "time zone {zone} is not in the pinned database")
            }
            Self::InvalidTime(reason) => f.write_str(reason),
            Self::Serialization(reason) => f.write_str(reason),
        }
    }
}

impl core::error::Error for ProjectionError {}

#[derive(Clone, Copy, Debug)]
struct Window {
    definite: Option<(i64, i64)>,
    possible: (i64, i64),
    /// The latest second at which a single point's unit may begin, which is
    /// where an exclusive end at that point stops possible coverage. Only
    /// meaningful for the window of a point.
    latest_start: i64,
    /// The earliest second at which a single point's unit may end, which is
    /// where an exclusive start at that point begins possible coverage. Only
    /// meaningful for the window of a point.
    earliest_end: i64,
}

fn date_start(date: aicortex_types::CivilDate) -> Result<NaiveDate, ProjectionError> {
    let month = u32::from(date.month().unwrap_or(1));
    let day = u32::from(date.day().unwrap_or(1));
    NaiveDate::from_ymd_opt(i32::from(date.year()), month, day)
        .ok_or_else(|| ProjectionError::InvalidTime(format!("invalid civil date {date}")))
}

fn date_end(date: aicortex_types::CivilDate) -> Result<NaiveDate, ProjectionError> {
    let start = date_start(date)?;
    match date.precision() {
        Precision::Year => NaiveDate::from_ymd_opt(i32::from(date.year()) + 1, 1, 1),
        Precision::Month => {
            let month = u32::from(date.month().unwrap_or(1));
            if month == 12 {
                NaiveDate::from_ymd_opt(i32::from(date.year()) + 1, 1, 1)
            } else {
                NaiveDate::from_ymd_opt(i32::from(date.year()), month + 1, 1)
            }
        }
        Precision::Day => start.succ_opt(),
        _ => None,
    }
    .ok_or_else(|| ProjectionError::InvalidTime(format!("civil date {date} has no end")))
}

fn naive(time: &aicortex_types::ZonedTime) -> Result<NaiveDateTime, ProjectionError> {
    let date = date_start(time.date())?;
    date.and_hms_opt(
        u32::from(time.hour_value()),
        u32::from(time.minute_value().unwrap_or(0)),
        u32::from(time.second_value().unwrap_or(0)),
    )
    .ok_or_else(|| ProjectionError::InvalidTime("invalid wall-clock time".to_owned()))
}

fn precision_duration(precision: Precision) -> Duration {
    match precision {
        Precision::Hour => Duration::hours(1),
        Precision::Minute => Duration::minutes(1),
        Precision::Second => Duration::seconds(1),
        _ => Duration::seconds(1),
    }
}

fn point_window(point: &TimePoint, policy: &ProjectionPolicy) -> Result<Window, ProjectionError> {
    if let Some(uncertainty) = point.uncertainty() {
        let first = zoned_window(uncertainty.earliest(), policy)?;
        let last = zoned_window(uncertainty.latest(), policy)?;
        return Ok(Window {
            definite: None,
            possible: (
                first.possible.0.min(last.possible.0),
                first.possible.1.max(last.possible.1),
            ),
            latest_start: first.latest_start.max(last.latest_start),
            earliest_end: first.earliest_end.min(last.earliest_end),
        });
    }
    match point.value() {
        TimeValue::Date(date) => {
            let start = date_start(*date)?
                .and_hms_opt(0, 0, 0)
                .ok_or_else(|| ProjectionError::InvalidTime("invalid day start".to_owned()))?
                .and_utc()
                .timestamp();
            let end = date_end(*date)?
                .and_hms_opt(0, 0, 0)
                .ok_or_else(|| ProjectionError::InvalidTime("invalid day end".to_owned()))?
                .and_utc()
                .timestamp();
            Ok(Window {
                definite: Some((start, end)),
                possible: (start, end),
                latest_start: start,
                earliest_end: end,
            })
        }
        TimeValue::DateTime(time) => zoned_window(time, policy),
    }
}

fn zoned_window(
    time: &aicortex_types::ZonedTime,
    policy: &ProjectionPolicy,
) -> Result<Window, ProjectionError> {
    let local = naive(time)?;
    let width = precision_duration(time.precision());
    let range = match time.zone() {
        Zone::Offset(seconds) => {
            let start = local.and_utc().timestamp() - i64::from(*seconds);
            let end = (local + width).and_utc().timestamp() - i64::from(*seconds);
            return Ok(Window {
                definite: Some((start, end)),
                possible: (start, end),
                latest_start: start,
                earliest_end: end,
            });
        }
        Zone::Floating => {
            let center = local.and_utc().timestamp();
            let widen = i64::from(policy.floating_window_seconds);
            return Ok(Window {
                definite: None,
                possible: (
                    center - widen,
                    (local + width).and_utc().timestamp() + widen,
                ),
                latest_start: center + widen,
                earliest_end: (local + width).and_utc().timestamp() - widen,
            });
        }
        Zone::Iana(name) => {
            let zone: chrono_tz::Tz = name
                .as_str()
                .parse()
                .map_err(|_| ProjectionError::UnknownTimeZone(name.to_string()))?;
            (zone, local)
        }
    };
    let (zone, start_local) = range;
    let resolve = |value: NaiveDateTime| match zone.from_local_datetime(&value) {
        LocalResult::Single(value) => Ok((value.timestamp(), value.timestamp())),
        LocalResult::Ambiguous(a, b) => Ok((
            a.timestamp().min(b.timestamp()),
            a.timestamp().max(b.timestamp()),
        )),
        LocalResult::None => Err(ProjectionError::InvalidTime(format!(
            "{value} does not exist in {zone}"
        ))),
    };
    let start = resolve(start_local)?;
    // The unit may end on a wall time a forward transition skips (01:59 on a
    // spring-forward night). It still ends, one width after it began.
    let end = resolve(start_local + width).unwrap_or_else(|_| {
        let width = width.num_seconds();
        (start.0 + width, start.1 + width)
    });
    let possible = (start.0, end.1);
    let definite = (start.0 == start.1 && end.0 == end.1).then_some((start.0, end.0));
    Ok(Window {
        definite,
        possible,
        latest_start: start.1,
        earliest_end: end.0,
    })
}

fn bound_window(bound: &ValidBound, policy: &ProjectionPolicy) -> Result<Window, ProjectionError> {
    match bound {
        ValidBound::Instant(point) => point_window(point, policy),
        ValidBound::Interval(interval) => interval_window(interval.start(), interval.end(), policy),
    }
}

fn interval_window(
    start: &Bound,
    end: &Bound,
    policy: &ProjectionPolicy,
) -> Result<Window, ProjectionError> {
    const MIN: i64 = i64::MIN / 4;
    const MAX: i64 = i64::MAX / 4;
    let start_window = match start {
        Bound::Open => (Some(MIN), MIN),
        Bound::Inclusive(point) => {
            let window = point_window(point, policy)?;
            (window.definite.map(|range| range.0), window.possible.0)
        }
        Bound::Exclusive(point) => {
            let window = point_window(point, policy)?;
            (window.definite.map(|range| range.1), window.earliest_end)
        }
    };
    let end_window = match end {
        Bound::Open => (Some(MAX), MAX),
        Bound::Inclusive(point) => {
            let window = point_window(point, policy)?;
            (window.definite.map(|range| range.1), window.possible.1)
        }
        Bound::Exclusive(point) => {
            let window = point_window(point, policy)?;
            (window.definite.map(|range| range.0), window.latest_start)
        }
    };
    let definite = match (start_window.0, end_window.0) {
        (Some(start), Some(end)) => Some((start, end)),
        _ => None,
    };
    Ok(Window {
        definite,
        possible: (start_window.1, end_window.1),
        latest_start: start_window.1,
        earliest_end: end_window.1,
    })
}

fn coverage(
    record: &ClaimRecord,
    query: Window,
    policy: &ProjectionPolicy,
) -> Result<Option<Certainty>, ProjectionError> {
    const MIN: i64 = i64::MIN / 4;
    const MAX: i64 = i64::MAX / 4;
    let valid = match &record.valid {
        ValidTime::Timeless => Window {
            definite: Some((MIN, MAX)),
            possible: (MIN, MAX),
            latest_start: MIN,
            earliest_end: MAX,
        },
        ValidTime::FromSourceTime => {
            let point = record.source_time.as_ref().ok_or_else(|| {
                ProjectionError::InvalidTime(format!(
                    "claim {} has no source time",
                    record.claim.id
                ))
            })?;
            let start = point_window(point, policy)?;
            Window {
                definite: start.definite.map(|value| (value.0, MAX)),
                possible: (start.possible.0, MAX),
                latest_start: start.possible.0,
                earliest_end: MAX,
            }
        }
        ValidTime::Explicit(interval) => interval_window(interval.start(), interval.end(), policy)?,
    };
    if let (Some(claim), Some(asked)) = (valid.definite, query.definite)
        && claim.0 <= asked.0
        && claim.1 >= asked.1
    {
        return Ok(Some(Certainty::Definite));
    }
    if valid.possible.0 <= query.possible.0 && valid.possible.1 >= query.possible.1 {
        return Ok(Some(Certainty::Possible));
    }
    Ok(None)
}

fn within_tx(recorded: crate::TxStamp, bound: &TxBound) -> bool {
    match bound {
        TxBound::Sequence(seq) => recorded.seq <= *seq,
        TxBound::RecordedAt(at) => recorded.recorded_at <= *at,
    }
}

/// Order by the source's revision number, when both claims have one and they
/// differ.
fn revision_order(left: &ClaimRecord, right: &ClaimRecord) -> Option<Ordering> {
    let order = left.source_seq?.cmp(&right.source_seq?);
    (order != Ordering::Equal).then_some(order)
}

/// Order by revision number, then by source time. `windows` holds the source
/// times that resolve; a claim without one is not ordered by time. Nor are two
/// whose windows overlap: either may be the later one (spec 052 D-22).
fn source_order(
    left: &ClaimRecord,
    right: &ClaimRecord,
    windows: &BTreeMap<ClaimId, (i64, i64)>,
) -> Ordering {
    revision_order(left, right).unwrap_or_else(|| {
        match (windows.get(&left.claim.id), windows.get(&right.claim.id)) {
            (Some(left), Some(right)) if left.1 <= right.0 => Ordering::Less,
            (Some(left), Some(right)) if right.1 <= left.0 => Ordering::Greater,
            _ => Ordering::Equal,
        }
    })
}

/// The claims a dominance relation removes. `beaten_by` maps a claim to the
/// claims that beat it directly. Claims that beat one another around a cycle
/// cannot be ordered, so they stand or fall together: a cycle is removed only
/// when a claim outside it beats one of its members. The relation therefore
/// never removes every claim.
fn outranked(beaten_by: &BTreeMap<ClaimId, BTreeSet<ClaimId>>) -> BTreeSet<ClaimId> {
    let mut beats: BTreeMap<ClaimId, Vec<ClaimId>> = BTreeMap::new();
    for (&loser, winners) in beaten_by {
        for &winner in winners {
            beats.entry(winner).or_default().push(loser);
        }
    }
    // Strongly connected components (Kosaraju): first the finishing order of
    // a depth-first walk from winners to losers, then walks back from it.
    let mut seen = BTreeSet::new();
    let mut finished = Vec::new();
    for &root in beats.keys() {
        let mut stack = vec![(root, false)];
        while let Some((id, done)) = stack.pop() {
            if done {
                finished.push(id);
            } else if seen.insert(id) {
                stack.push((id, true));
                let losers = beats.get(&id).into_iter().flatten();
                stack.extend(losers.map(|&loser| (loser, false)));
            }
        }
    }
    let mut assigned = BTreeSet::new();
    let mut removed = BTreeSet::new();
    for &root in finished.iter().rev() {
        let mut cycle = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if assigned.insert(id) {
                cycle.insert(id);
                stack.extend(beaten_by.get(&id).into_iter().flatten());
            }
        }
        if cycle.iter().any(|id| {
            beaten_by
                .get(id)
                .is_some_and(|winners| !winners.is_subset(&cycle))
        }) {
            removed.extend(cycle);
        }
    }
    removed
}

/// Drop what `beaten_by` removes from `active`, crediting each removed claim
/// to the claims that beat it.
fn supersede(
    active: &mut Vec<(&ClaimRecord, Certainty)>,
    superseded: &mut BTreeMap<ClaimId, BTreeSet<ClaimId>>,
    beaten_by: &BTreeMap<ClaimId, BTreeSet<ClaimId>>,
) {
    let removed = outranked(beaten_by);
    for (&loser, winners) in beaten_by {
        if removed.contains(&loser) {
            for &winner in winners {
                superseded.entry(winner).or_default().insert(loser);
            }
        }
    }
    active.retain(|(record, _)| !removed.contains(&record.claim.id));
}

/// Reduce `active` by authority and then by the predicate's rule (B-8), for a
/// rule that lets one value replace another.
fn reduce(
    active: &mut Vec<(&ClaimRecord, Certainty)>,
    superseded: &mut BTreeMap<ClaimId, BTreeSet<ClaimId>>,
    unresolved: &mut BTreeSet<UnresolvedClaim>,
    rule: SupersessionRule,
    policy: &ProjectionPolicy,
) {
    let max_authority = active
        .iter()
        .map(|(record, _)| record.authority)
        .max()
        .unwrap_or(AuthorityLevel::Inferred);
    active.retain(|(record, _)| record.authority == max_authority);
    if rule != SupersessionRule::BySourceOrder {
        return;
    }
    let mut windows = BTreeMap::new();
    for (record, _) in active.iter() {
        let Some(point) = &record.source_time else {
            continue;
        };
        match point_window(point, policy) {
            Ok(window) => {
                windows.insert(record.claim.id, window.possible);
            }
            Err(error)
                if active.iter().any(|(other, _)| {
                    other.claim.id != record.claim.id
                        && other.source_time.is_some()
                        && revision_order(record, other).is_none()
                }) =>
            {
                unresolved.insert(UnresolvedClaim {
                    claim_id: record.claim.id,
                    time: UnresolvedTime::Source,
                    reason: error.to_string(),
                });
            }
            // Revision numbers alone decide; the time is unused.
            Err(_) => {}
        }
    }
    let mut beaten_by: BTreeMap<ClaimId, BTreeSet<ClaimId>> = BTreeMap::new();
    for (left, _) in active.iter() {
        for (right, _) in active.iter() {
            if source_order(right, left, &windows) == Ordering::Greater {
                beaten_by
                    .entry(left.claim.id)
                    .or_default()
                    .insert(right.claim.id);
            }
        }
    }
    supersede(active, superseded, &beaten_by);
}

fn candidate(
    record: &ClaimRecord,
    certainty: Certainty,
    superseded: Vec<ClaimId>,
) -> ProjectionCandidate {
    ProjectionCandidate {
        claim_id: record.claim.id,
        value: record.claim.value.clone(),
        authority: record.authority,
        sourcing: record.admission.sourcing,
        certainty,
        superseded,
        provenance: record.claim.provenance.clone(),
        hostile_content: record.hostile_content,
        origin_erased: record.origin_erased,
    }
}

/// Compute the current view using only explicit arguments.
///
/// # Errors
///
/// A history that [is not complete](ClaimHistory::is_complete),
/// invalid policy identity, time-zone value, civil time, or serialization.
pub fn project(
    history: &ClaimHistory,
    as_of: AsOf,
    policy: &ProjectionPolicy,
) -> Result<CurrentView, ProjectionError> {
    if !history.is_complete() {
        return Err(ProjectionError::PartialHistory);
    }
    if policy.time_zone_database != SUPPORTED_TZDB_VERSION {
        return Err(ProjectionError::UnsupportedTimeZoneDatabase(
            policy.time_zone_database.clone(),
        ));
    }
    let query = bound_window(&as_of.valid, policy)?;
    let retracted: BTreeSet<ClaimId> = history
        .retractions()
        .iter()
        .filter(|item| within_tx(item.tx, &as_of.knowledge))
        .map(|item| item.target)
        .collect();
    let mut grouped: BTreeMap<SlotId, Vec<(&ClaimRecord, Certainty)>> = BTreeMap::new();
    let mut unresolved: BTreeMap<SlotId, BTreeSet<UnresolvedClaim>> = BTreeMap::new();
    // The rule of each slot: the one registered with the newest predicate
    // version among its claims (D-25).
    let mut rules: BTreeMap<SlotId, (u32, SupersessionRule)> = BTreeMap::new();
    for record in history.claims().values() {
        if !within_tx(record.tx, &as_of.knowledge) {
            continue;
        }
        let version = record.claim.predicate.version;
        let rule = rules
            .entry(record.slot_id())
            .or_insert((version, record.supersession));
        if version > rule.0 {
            *rule = (version, record.supersession);
        }
        let covered = match coverage(record, query, policy) {
            Ok(covered) => covered,
            // A retracted claim cannot win, so a time of its own that cannot
            // be resolved does not fail the view.
            Err(_) if retracted.contains(&record.claim.id) => None,
            Err(error) => {
                unresolved
                    .entry(record.slot_id())
                    .or_default()
                    .insert(UnresolvedClaim {
                        claim_id: record.claim.id,
                        time: UnresolvedTime::Valid,
                        reason: error.to_string(),
                    });
                None
            }
        };
        let Some(certainty) = covered else {
            grouped.entry(record.slot_id()).or_default();
            continue;
        };
        if certainty == Certainty::Possible && !policy.possible_counts {
            grouped.entry(record.slot_id()).or_default();
            continue;
        }
        grouped
            .entry(record.slot_id())
            .or_default()
            .push((record, certainty));
    }

    let mut slots = Vec::new();
    let mut proposals = BTreeSet::new();
    for (slot, all) in grouped {
        let had_candidates = !all.is_empty();
        let mut unresolved = unresolved.remove(&slot).unwrap_or_default();
        let mut active: Vec<(&ClaimRecord, Certainty)> = all
            .into_iter()
            .filter(|(record, _)| !retracted.contains(&record.claim.id))
            .collect();
        if active.is_empty() {
            slots.push(SlotView {
                slot,
                state: if had_candidates {
                    SlotState::Retracted
                } else {
                    SlotState::Absent
                },
                unresolved: unresolved.into_iter().collect(),
            });
            continue;
        }

        let active_ids: BTreeSet<ClaimId> = active.iter().map(|(r, _)| r.claim.id).collect();
        let mut superseded: BTreeMap<ClaimId, BTreeSet<ClaimId>> = BTreeMap::new();
        let mut beaten_by: BTreeMap<ClaimId, BTreeSet<ClaimId>> = BTreeMap::new();
        for relation in history.relations().iter().filter(|relation| {
            within_tx(relation.tx, &as_of.knowledge)
                && relation.relation.kind() == RelationKind::Supersedes
        }) {
            let from = relation.relation.from();
            let RelationTarget::Claim(to) = relation.relation.to() else {
                continue;
            };
            if !active_ids.contains(&from) || !active_ids.contains(&to) {
                continue;
            }
            let Some(target) = history.claims().get(&to) else {
                continue;
            };
            if relation.authority >= target.authority {
                beaten_by.entry(to).or_default().insert(from);
            }
        }
        supersede(&mut active, &mut superseded, &beaten_by);

        let rule = rules
            .get(&slot)
            .map_or(SupersessionRule::ExplicitOnly, |(_, rule)| *rule);
        // Values that accumulate coexist: none is ranked, none conflicts.
        let accumulates = rule == SupersessionRule::Accumulate;
        let user_supplier_conflict = active.iter().any(|(user, _)| {
            user.admission.sourcing == Sourcing::User
                && active.iter().any(|(supplier, _)| {
                    supplier.admission.sourcing == Sourcing::Supplier
                        && user.claim.value != supplier.claim.value
                })
        });

        if accumulates {
            // Only the explicit relations above remove a value.
        } else if user_supplier_conflict {
            // Neither side is ranked against the other. Each is reduced among
            // its own claims alone, so nothing else can hide it (D-17). A seed
            // is of neither side, and the owner's statement outranks it (D-23).
            let mut kept: BTreeSet<ClaimId> = BTreeSet::new();
            for own in [Sourcing::User, Sourcing::Supplier] {
                let mut side = active.clone();
                side.retain(|(record, _)| record.admission.sourcing == own);
                reduce(&mut side, &mut superseded, &mut unresolved, rule, policy);
                kept.extend(side.iter().map(|(record, _)| record.claim.id));
            }
            active.retain(|(record, _)| kept.contains(&record.claim.id));
        } else {
            reduce(&mut active, &mut superseded, &mut unresolved, rule, policy);
        }

        active.sort_by_key(|(record, _)| record.claim.id);
        let mut candidates: Vec<ProjectionCandidate> = active
            .iter()
            .map(|(record, certainty)| {
                candidate(
                    record,
                    *certainty,
                    superseded
                        .remove(&record.claim.id)
                        .unwrap_or_default()
                        .into_iter()
                        .collect(),
                )
            })
            .collect();
        candidates.sort_by_key(|item| item.claim_id);
        let equal = candidates
            .first()
            .is_none_or(|first| candidates.iter().all(|item| item.value == first.value));
        let state = if equal || accumulates {
            SlotState::Value(candidates)
        } else {
            for (index, left) in candidates.iter().enumerate() {
                for right in candidates.iter().skip(index + 1) {
                    if left.value != right.value {
                        proposals.insert(ConflictProposal::new(left.claim_id, right.claim_id));
                    }
                }
            }
            SlotState::Conflicted(candidates)
        };
        slots.push(SlotView {
            slot,
            state,
            unresolved: unresolved.into_iter().collect(),
        });
    }
    slots.sort_by(|left, right| left.slot.cmp(&right.slot));
    let conflict_proposals: Vec<_> = proposals.into_iter().collect();
    let high_water = history.high_water();
    let policy_digest = policy.digest();
    let digest_bytes = serde_json::to_vec(&(
        &as_of,
        high_water,
        &policy.version,
        &policy_digest,
        &slots,
        &conflict_proposals,
    ))
    .map_err(|error| ProjectionError::Serialization(error.to_string()))?;
    Ok(CurrentView {
        as_of,
        history_high_water: high_water,
        policy_version: policy.version.clone(),
        policy_digest,
        slots,
        conflict_proposals,
        digest: format!("blake3:{}", blake3::hash(&digest_bytes).to_hex()),
    })
}

//! What came back for a request (spec 045 B-7, B-9, D-51).
//!
//! A handback is in the bytes of the event that reports the work, a step or a report from
//! outside, and in no table of its own. So whatever removes those bytes removes it too.

use aicortex_types::coordination_finding::Finding;
use aicortex_types::coordination_handback::Handback;
use aicortex_types::{EventRef, RequestId, Scope};
use rahi_store::{StoreHandle, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::CoordinationReader;
use crate::coordination_read::{Read, look_at, visible};
use crate::coordination_repo::{Denial, Sender, broken, count, read_json};

/// The most reports of work in one page.
pub const MAX_HANDBACKS: u32 = 50;
/// The most verifications that are shown beside one report of work.
pub const MAX_VERIFICATIONS: usize = 16;

/// What a report of work has of a handback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandedBack {
    /// This one.
    Given(Box<Handback>),
    /// It came with none.
    None,
    /// Its bytes are gone, and nothing tells whether it had one.
    Removed,
    /// It has something in its place that is none. An archive can bring that.
    Unreadable,
}

/// What somebody else found of a commit that a handback names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    /// The finding, with who checked.
    pub finding: Finding,
    /// Who reported it.
    pub by: Sub,
    /// Through which client.
    pub client: Option<String>,
    /// The number of its report in the scope.
    pub report: u64,
}

/// One report of work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkReport {
    /// Its number in the scope.
    pub seq: u64,
    /// Who sent it.
    pub by: Sub,
    /// Through which client.
    pub client: Option<String>,
    /// Its source and id.
    pub event: EventRef,
    /// The revision that it answers.
    pub revision: u32,
    /// When it was recorded.
    pub recorded: UnixSeconds,
    /// Whether it moved the request. A report from outside moves nothing.
    pub step: bool,
    /// Whether it is history of an archive. It says who imported it (D-45).
    pub archived: bool,
    /// What came with it.
    pub handback: HandedBack,
    /// The verifications by others that stand about a commit that it names, at most
    /// [`MAX_VERIFICATIONS`].
    pub verified: Vec<Verified>,
    /// Whether there are more of these.
    pub more_verified: bool,
}

/// A page of the reports of work about one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkReports {
    /// In the order they were recorded.
    pub reports: Vec<WorkReport>,
    /// Whether there are more.
    pub more: bool,
}

#[derive(Deserialize)]
struct Row {
    seq: u64,
    by: Sub,
    client: String,
    event: EventRef,
    revision: u32,
    recorded: UnixSeconds,
    step: u64,
    archived: u64,
    removed: u64,
    said: Option<String>,
    verified: Vec<VerifiedRow>,
}

#[derive(Deserialize)]
struct VerifiedRow {
    finding: String,
    by: Sub,
    client: String,
    report: u64,
}

#[derive(Deserialize)]
struct Page {
    erased: u64,
    reports: Vec<Row>,
}

fn named(client: String) -> Option<String> {
    Some(client).filter(|client| !client.is_empty())
}

impl VerifiedRow {
    fn read(self) -> Result<Verified, Error> {
        Ok(Verified {
            finding: read_json(&self.finding)?,
            by: self.by,
            client: named(self.client),
            report: self.report,
        })
    }
}

impl Row {
    fn read(self) -> Result<WorkReport, Error> {
        let handback = match self.said.as_deref() {
            _ if self.removed == 1 => HandedBack::Removed,
            None | Some("null") => HandedBack::None,
            Some(said) => serde_json::from_str(said).map_or(HandedBack::Unreadable, |said| {
                HandedBack::Given(Box::new(said))
            }),
        };
        let more_verified = self.verified.len() > MAX_VERIFICATIONS;
        let verified = self.verified.into_iter().take(MAX_VERIFICATIONS);
        Ok(WorkReport {
            seq: self.seq,
            by: self.by,
            client: named(self.client),
            event: self.event,
            revision: self.revision,
            recorded: self.recorded,
            step: self.step == 1,
            archived: self.archived == 1,
            handback,
            verified: verified.map(VerifiedRow::read).collect::<Result<_, _>>()?,
            more_verified,
        })
    }
}

impl CoordinationReader {
    /// What was reported of the work on a request after the number `after`, with the
    /// handbacks, for whoever sees the request. At most [`MAX_HANDBACKS`].
    ///
    /// # Errors
    ///
    /// As [`CoordinationReader::snapshot`].
    pub async fn handbacks(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        request: &RequestId,
        after: u64,
        limit: u32,
    ) -> Result<Read<WorkReports>, Error> {
        let limit = limit.clamp(1, MAX_HANDBACKS);
        // The bytes are a sender's own, and those of an archive need not be JSON for this.
        // What is taken from them is joined to a text so that it stays one in the answer.
        let found = format!(
            "WITH work AS (
                 SELECT e.*, o.object_id IS NULL AS removed,
                     CASE WHEN json_valid(CAST(o.bytes AS TEXT))
                         THEN (CAST(o.bytes AS TEXT) -> '$.handback') || ''
                         WHEN o.object_id IS NOT NULL THEN '\"\"' END AS said
                 FROM coordination_event e LEFT JOIN coordination_object o
                     ON o.scope_id = e.scope_id AND o.object_id = e.original
                 WHERE e.scope_id = ?1 AND e.request_id = ?6 AND e.kind = 'work-reported'
                     AND e.seq > ?7
                 ORDER BY e.seq LIMIT ?8)
             SELECT json_object(
                 'erased', EXISTS (SELECT 1 FROM coordination_request r WHERE r.scope_id = ?1
                     AND r.request_id = ?6 AND r.erased IS NOT NULL),
                 'reports', json((SELECT json_group_array(json_object(
                     'seq', w.seq, 'by', w.subject, 'client', w.client,
                     'event', json_object('source', w.source, 'id', w.event_id),
                     'revision', w.revision, 'recorded', w.recorded,
                     'step', w.version IS NOT NULL, 'archived', w.archived,
                     'removed', w.removed, 'said', w.said,
                     'verified', json((SELECT json_group_array(json_object('finding', v.finding,
                             'by', v.subject, 'client', v.client, 'report', v.seq))
                         FROM (SELECT f.* FROM coordination_finding f
                                 INDEXED BY coordination_finding_request
                             WHERE f.scope_id = ?1 AND f.request_id = ?6 AND f.stands = 1
                                 AND f.admitted = 1 AND f.value <> 'unknown'
                                 AND f.finding ->> '$.aspect' = 'verification'
                                 AND f.subject <> w.subject AND w.archived = 0
                                 AND f.finding ->> '$.commit' IN (
                                     SELECT t.value FROM json_tree(w.said) t
                                     WHERE t.key = 'commit')
                             ORDER BY f.seq, f.place LIMIT ?9) v))))
                     FROM (SELECT * FROM work ORDER BY seq) w)))
             WHERE EXISTS (SELECT 1 FROM coordination_request r
                     WHERE r.scope_id = ?1 AND r.request_id = ?6)
                 AND {}",
            visible("?6")
        );
        let with = vec![
            Value::from(request.as_str()),
            Value::Integer(count(after)?),
            Value::from(limit.saturating_add(1)),
            Value::Integer(i64::try_from(MAX_VERIFICATIONS + 1).map_err(|_| broken())?),
        ];
        let found = match look_at(store, scope, by, &found, with).await? {
            Ok(Some(found)) => found,
            Ok(None) => return Ok(Read::Refused(Denial::UnknownRequest)),
            Err(denial) => return Ok(Read::Refused(denial)),
        };
        let page: Page = read_json(&found)?;
        if page.erased == 1 {
            return Ok(Read::Refused(Denial::Erased));
        }
        let limit = usize::try_from(limit).map_err(|_| broken())?;
        let more = page.reports.len() > limit;
        let reports = page.reports.into_iter().take(limit).map(Row::read);
        Ok(Read::Found(WorkReports {
            reports: reports.collect::<Result<_, _>>()?,
            more,
        }))
    }
}

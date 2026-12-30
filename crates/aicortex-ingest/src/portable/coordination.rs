//! The coordination of a scope in an archive (spec 045 B-11, D-44).
//!
//! It is history: what was asked, what happened, what was found and what was settled.
//! Grants, cursors, wakeups and deliveries stay behind, and so does everything that was
//! erased. Whether a caller may have it is decided before this is called.

use aicortex_store::{ReadStore, as_base64};
use rahi_store::{Blob, Value};
use rahi_types::Error;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::export::{ArchiveSink, Run, int, parse, text};
use super::{
    BytesRecord, ClaimedRecord, CoordinationEventRecord, CoordinationFindingRecord,
    CoordinationRequestRecord, CoordinationSettlementRecord, Kind, RECORD_VERSION, RevisionRecord,
};

/// The kinds of the section, which are in the counts only when it is there.
pub(super) const KINDS: [Kind; 4] = [
    Kind::CoordinationSettlements,
    Kind::CoordinationFindings,
    Kind::CoordinationEvents,
    Kind::CoordinationRequests,
];

/// Rows per read. An object is at most 1 MiB, so this bounds a page.
const PAGE: u64 = 16;

#[derive(PartialEq, Deserialize)]
pub(super) struct Erased {
    epoch: String,
    requests: u64,
    last: u64,
}

#[derive(Deserialize)]
struct RequestRow {
    id: String,
    revision: u32,
    version: u64,
    conversation: String,
    by: String,
    work: String,
    assignee: Option<String>,
    resolved_by: Option<String>,
    erased: i64,
    created: u64,
    changed: u64,
    content: Option<String>,
    resolution: Option<String>,
}

#[derive(Deserialize)]
struct EventRow {
    seq: u64,
    by: String,
    client: String,
    source: String,
    id: String,
    kind: String,
    conversation: String,
    request: Option<String>,
    revision: Option<u32>,
    version: Option<u64>,
    work: Option<String>,
    run: Option<String>,
    recorded: u64,
    bytes: Option<Blob>,
    algorithm: Option<String>,
    digest: Option<String>,
    claimed: Option<String>,
}

#[derive(Deserialize)]
struct FindingRow {
    report: u64,
    place: u32,
    request: Option<String>,
    by: String,
    client: String,
    run: Option<String>,
    observed: u64,
    admitted: i64,
    stands: i64,
    corrected_by: Option<u64>,
    finding: String,
}

#[derive(Deserialize)]
struct SettlementRow {
    seq: u64,
    report: u64,
    place: u32,
    kept: i64,
    reason: String,
}

const ERASED_SQL: &str = "SELECT h.epoch AS epoch,
        (SELECT COUNT(r.erased) FROM coordination_request r WHERE r.scope_id = ?1) AS requests,
        (SELECT COALESCE(MAX(e.seq), 0) FROM coordination_event e
            WHERE e.scope_id = ?1 AND e.kind = 'content-erased') AS last
    FROM coordination_head h WHERE h.scope_id = ?1";

const REQUESTS_SQL: &str = "SELECT r.request_id AS id, r.revision AS revision,
        r.version AS version, r.conversation AS conversation, r.created_by AS \"by\",
        r.work AS work, r.assignee_subject AS assignee, r.resolved_by AS resolved_by,
        r.erased IS NOT NULL AS erased, r.created AS created, r.changed AS changed,
        CAST(c.bytes AS TEXT) AS content, CAST(s.bytes AS TEXT) AS resolution
    FROM coordination_request r
    LEFT JOIN coordination_object c ON c.scope_id = r.scope_id AND c.object_id = r.content
        AND r.erased IS NULL
    LEFT JOIN coordination_object s ON s.scope_id = r.scope_id AND s.object_id = r.resolution
        AND r.erased IS NULL
    WHERE r.scope_id = ?1 AND (r.request_id, r.revision) > (?3, ?4)
    ORDER BY r.request_id, r.revision LIMIT ?2";

/// An event has one row of history at most: both tables have the same primary key.
const EVENTS_SQL: &str = "SELECT e.seq AS seq, e.subject AS \"by\", e.client AS client,
        e.source AS source, e.event_id AS id, e.kind AS kind, e.conversation AS conversation,
        e.request_id AS request, e.revision AS revision, e.version AS version, e.work AS work,
        e.run AS run, e.recorded AS recorded, o.bytes AS bytes, o.algorithm AS algorithm,
        o.digest AS digest,
        CASE WHEN h.seq IS NOT NULL THEN json_object('seq', h.said_seq, 'by', h.said_by,
            'client', NULLIF(h.said_client, ''), 'revision', h.said_revision,
            'version', h.said_version, 'work', h.said_work,
            'recorded', h.said_recorded) END AS claimed
    FROM coordination_event e
    LEFT JOIN coordination_history h ON h.scope_id = e.scope_id AND h.seq = e.seq
    LEFT JOIN coordination_object o ON o.scope_id = e.scope_id AND o.object_id = e.original
    WHERE e.scope_id = ?1 AND e.seq > ?3 ORDER BY e.seq LIMIT ?2";

const FINDINGS_SQL: &str = "SELECT f.seq AS report, f.place AS place, f.request_id AS request,
        f.subject AS \"by\", f.client AS client, f.run AS run, f.observed AS observed,
        f.admitted AS admitted, f.stands AS stands, f.withdrawn AS corrected_by,
        f.finding AS finding
    FROM coordination_finding f WHERE f.scope_id = ?1 AND (f.seq, f.place) > (?3, ?4)
    ORDER BY f.seq, f.place LIMIT ?2";

const SETTLEMENTS_SQL: &str = "SELECT s.seq AS seq, s.finding_seq AS report,
        s.finding_place AS place, s.kept AS kept, s.reason AS reason
    FROM coordination_settlement s
    WHERE s.scope_id = ?1 AND (s.seq, s.finding_seq, s.finding_place) > (?3, ?4, ?5)
    ORDER BY s.seq, s.finding_seq, s.finding_place LIMIT ?2";

fn client(name: String) -> Option<String> {
    Some(name).filter(|name| !name.is_empty())
}

fn original(
    bytes: Option<Blob>,
    algorithm: Option<String>,
    digest: Option<String>,
) -> Option<BytesRecord> {
    let bytes = bytes?;
    Some(BytesRecord {
        form: "original".to_owned(),
        encoding: "base64".to_owned(),
        algorithm: algorithm?,
        digest: digest?,
        bytes: bytes.as_slice().len() as u64,
        data: as_base64(bytes.as_slice()),
    })
}

impl<S: ReadStore, K: ArchiveSink> Run<'_, S, K> {
    /// What every erasure in the scope's coordination changes: that of the scope takes
    /// its head, and that of a request marks the request and is an event.
    pub(super) async fn coordination_erased(&self) -> Result<Option<Erased>, Error> {
        let of = vec![Value::from(&self.id)];
        let rows = self.store.query_consistent(ERASED_SQL, of).await?;
        Ok(rows.into_iter().next())
    }

    async fn page<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        after: &[Value],
    ) -> Result<Vec<T>, Error> {
        let mut with = vec![Value::from(&self.id), int(PAGE)];
        with.extend_from_slice(after);
        self.store.query_consistent(sql, with).await
    }

    /// Write the section. What refers comes before what it refers to.
    pub(super) async fn coordination(&mut self) -> Result<(), Error> {
        self.settlements().await?;
        self.findings().await?;
        self.coordination_events().await?;
        self.requests().await
    }

    async fn settlements(&mut self) -> Result<(), Error> {
        let mut after = vec![int(0), int(0), int(0)];
        loop {
            let rows: Vec<SettlementRow> = self.page(SETTLEMENTS_SQL, &after).await?;
            let Some(last) = rows.last() else {
                return Ok(());
            };
            after = vec![int(last.seq), int(last.report), int(last.place.into())];
            for row in rows {
                let record = CoordinationSettlementRecord {
                    schema_version: RECORD_VERSION,
                    seq: row.seq,
                    report: row.report,
                    place: row.place,
                    kept: row.kept == 1,
                    reason: row.reason,
                };
                let kind = Kind::CoordinationSettlements;
                self.out.record(kind, &record).await?;
            }
        }
    }

    async fn findings(&mut self) -> Result<(), Error> {
        let mut after = vec![int(0), int(0)];
        loop {
            let rows: Vec<FindingRow> = self.page(FINDINGS_SQL, &after).await?;
            let Some(last) = rows.last() else {
                return Ok(());
            };
            after = vec![int(last.report), int(last.place.into())];
            for row in rows {
                let record = CoordinationFindingRecord {
                    schema_version: RECORD_VERSION,
                    report: row.report,
                    place: row.place,
                    request: row.request,
                    by: row.by,
                    client: client(row.client),
                    run: row.run,
                    observed: row.observed,
                    admitted: row.admitted == 1,
                    stands: row.stands == 1,
                    corrected_by: row.corrected_by,
                    finding: parse("coordination finding", &row.finding)?,
                };
                self.out.record(Kind::CoordinationFindings, &record).await?;
            }
        }
    }

    async fn coordination_events(&mut self) -> Result<(), Error> {
        let mut after = vec![int(0)];
        loop {
            let rows: Vec<EventRow> = self.page(EVENTS_SQL, &after).await?;
            let Some(last) = rows.last() else {
                return Ok(());
            };
            after = vec![int(last.seq)];
            for row in rows {
                let request = row.request.zip(row.revision);
                let claimed = row.claimed.as_deref();
                let claimed = claimed.map(|text| parse::<ClaimedRecord>("claim", text));
                let record = CoordinationEventRecord {
                    schema_version: RECORD_VERSION,
                    seq: row.seq,
                    by: row.by,
                    client: client(row.client),
                    source: row.source,
                    id: row.id,
                    kind: row.kind,
                    conversation: row.conversation,
                    request: request.map(|(id, revision)| RevisionRecord { id, revision }),
                    version: row.version,
                    work: row.work,
                    run: row.run,
                    recorded: row.recorded,
                    original: original(row.bytes, row.algorithm, row.digest),
                    claimed: claimed.transpose()?,
                };
                self.out.record(Kind::CoordinationEvents, &record).await?;
            }
        }
    }

    async fn requests(&mut self) -> Result<(), Error> {
        let mut after = vec![text(""), int(0)];
        loop {
            let rows: Vec<RequestRow> = self.page(REQUESTS_SQL, &after).await?;
            let Some(last) = rows.last() else {
                return Ok(());
            };
            after = vec![text(&last.id), int(last.revision.into())];
            for row in rows {
                let read = |document: Option<String>| {
                    let document = document.as_deref();
                    document
                        .map(|text| parse("coordination text", text))
                        .transpose()
                };
                let record = CoordinationRequestRecord {
                    schema_version: RECORD_VERSION,
                    id: row.id,
                    revision: row.revision,
                    version: row.version,
                    conversation: row.conversation,
                    by: row.by,
                    work: row.work,
                    assignee: row.assignee,
                    resolved_by: row.resolved_by,
                    erased: row.erased == 1,
                    created: row.created,
                    changed: row.changed,
                    content: read(row.content)?,
                    resolution: read(row.resolution)?,
                };
                self.out.record(Kind::CoordinationRequests, &record).await?;
            }
        }
    }
}

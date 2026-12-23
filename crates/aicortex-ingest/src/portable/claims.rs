//! Typed claim history in an archive (spec 042 B-1, D-5; 050 to 052).
//!
//! The three tables a projection is computed from: claims, the relations
//! between them, and their retractions. Proposals and admission evidence stay
//! behind; a claim names the proposal and the policy it was admitted under.

use std::collections::BTreeSet;

use aicortex_claims::{AdmissionRef, Retraction};
use aicortex_store::ReadStore;
use aicortex_types::{Claim, ClaimRelation, Provenance};
use rahi_types::Error;
use serde::Deserialize;

use super::export::{ArchiveSink, Known, PAGE, Run, actor, int, json, named, origin, parse, text};
use super::{
    AdmissionRecord, ClaimRecord, ClaimRelationRecord, ClaimRetractionRecord, Kind, Origin,
    PredicateRecord, RECORD_VERSION, SubjectRecord,
};

#[derive(Deserialize)]
struct RelationRow {
    from_claim_id: String,
    relation_kind: String,
    to_kind: String,
    to_id: String,
    tx_seq: u64,
    recorded_at: u64,
    authority: String,
    document: Option<String>,
}

#[derive(Deserialize)]
struct RetractionRow {
    claim_id: String,
    tx_seq: u64,
    recorded_at: u64,
    document: Option<String>,
}

#[derive(Deserialize)]
struct ClaimRow {
    claim_id: String,
    tx_seq: u64,
    recorded_at: u64,
    valid_time: String,
    source_time: Option<String>,
    source_seq: Option<u64>,
    authority: String,
    sourcing: String,
    admission: String,
    supersession: String,
    hostile_content: i64,
    origin_erased: i64,
    claim: Option<String>,
    predicate_namespace: String,
    predicate_name: String,
    predicate_version: u32,
}

const RELATIONS_SQL: &str = "SELECT r.from_claim_id AS from_claim_id,
        r.relation_kind AS relation_kind, r.to_kind AS to_kind, r.to_id AS to_id,
        r.tx_seq AS tx_seq, r.recorded_at AS recorded_at, r.authority AS authority,
        CASE WHEN c.erased = 0 THEN r.document END AS document
    FROM claim_relation r
    JOIN claim_history c ON c.scope_id = r.scope_id AND c.claim_id = r.from_claim_id
    WHERE r.scope_id = ?1
      AND (r.from_claim_id, r.relation_kind, r.to_kind, r.to_id) > (?3, ?4, ?5, ?6)
      AND CASE r.to_kind
        WHEN 'claim' THEN EXISTS (SELECT 1 FROM claim_history t
            WHERE t.scope_id = r.scope_id AND t.claim_id = r.to_id)
        ELSE EXISTS (SELECT 1 FROM memory t
            WHERE t.scope_id = r.scope_id AND t.id = r.to_id) END
    ORDER BY r.from_claim_id, r.relation_kind, r.to_kind, r.to_id LIMIT ?2";

/// Erasing a claim blanks its retraction's document to JSON `null` (052 B-12),
/// so an erased claim's document is not read here at all.
const RETRACTIONS_SQL: &str = "SELECT r.target_claim_id AS claim_id, r.tx_seq AS tx_seq,
        r.recorded_at AS recorded_at, CASE WHEN c.erased = 0 THEN r.document END AS document
    FROM claim_retraction r
    JOIN claim_history c ON c.scope_id = r.scope_id AND c.claim_id = r.target_claim_id
    WHERE r.scope_id = ?1 AND (r.target_claim_id, r.tx_seq) > (?3, ?4)
    ORDER BY r.target_claim_id, r.tx_seq LIMIT ?2";

const CLAIMS_SQL: &str = "SELECT claim_id, tx_seq, recorded_at, valid_time, source_time,
        source_seq, authority, sourcing, admission, supersession, hostile_content, origin_erased,
        CASE WHEN erased = 0 THEN claim END AS claim,
        predicate_namespace, predicate_name, predicate_version
    FROM claim_history WHERE scope_id = ?1 AND tx_seq > ?3 ORDER BY tx_seq LIMIT ?2";

impl<S: ReadStore, K: ArchiveSink> Run<'_, S, K> {
    pub(super) async fn claims(&mut self) -> Result<(), Error> {
        self.relations().await?;
        self.retractions().await?;
        let mut after = 0;
        loop {
            let rows: Vec<ClaimRow> = self.rows(CLAIMS_SQL, &[int(after)]).await?;
            let more = rows.len() == PAGE;
            after = rows.last().map_or(after, |row| row.tx_seq);
            let mut claims = Vec::with_capacity(rows.len());
            let mut ids = BTreeSet::new();
            for row in rows {
                let claim: Option<Claim> = row
                    .claim
                    .as_deref()
                    .map(|document| parse("claim", document))
                    .transpose()?;
                if let Some(claim) = &claim {
                    ids.extend(named(&claim.provenance));
                }
                claims.push((row, claim));
            }
            let known = self.known(&ids).await?;
            for (row, claim) in claims {
                let record = claim_record(row, claim, &known)?;
                self.out.record(Kind::Claims, &record).await?;
            }
            if !more {
                return Ok(());
            }
        }
    }

    async fn relations(&mut self) -> Result<(), Error> {
        let mut after = vec![text(""), text(""), text(""), text("")];
        loop {
            let rows: Vec<RelationRow> = self.rows(RELATIONS_SQL, &after).await?;
            let more = rows.len() == PAGE;
            for row in rows {
                after = vec![
                    text(&row.from_claim_id),
                    text(&row.relation_kind),
                    text(&row.to_kind),
                    text(&row.to_id),
                ];
                let relation: Option<ClaimRelation> = row
                    .document
                    .as_deref()
                    .map(|document| parse("claim relation", document))
                    .transpose()?;
                let provenance = match &relation {
                    Some(relation) => Some(self.origin_of(relation.provenance()).await?),
                    None => None,
                };
                let record = ClaimRelationRecord {
                    schema_version: RECORD_VERSION,
                    from: row.from_claim_id,
                    kind: row.relation_kind,
                    to_kind: row.to_kind,
                    to: row.to_id,
                    tx_seq: row.tx_seq,
                    recorded_at: row.recorded_at,
                    authority: row.authority,
                    provenance,
                };
                self.out.record(Kind::ClaimRelations, &record).await?;
            }
            if !more {
                return Ok(());
            }
        }
    }

    async fn retractions(&mut self) -> Result<(), Error> {
        let mut after = vec![text(""), int(0)];
        loop {
            let rows: Vec<RetractionRow> = self.rows(RETRACTIONS_SQL, &after).await?;
            let more = rows.len() == PAGE;
            for row in rows {
                after = vec![text(&row.claim_id), int(row.tx_seq)];
                let mut record = ClaimRetractionRecord {
                    schema_version: RECORD_VERSION,
                    claim_id: row.claim_id,
                    tx_seq: row.tx_seq,
                    recorded_at: row.recorded_at,
                    ..Default::default()
                };
                if let Some(document) = row.document {
                    let retraction: Retraction = parse("claim retraction", &document)?;
                    record.provenance = Some(self.origin_of(&retraction.provenance).await?);
                    record.reason = Some(retraction.reason);
                    record.by = Some(actor(retraction.by));
                }
                self.out.record(Kind::ClaimRetractions, &record).await?;
            }
            if !more {
                return Ok(());
            }
        }
    }

    async fn origin_of(&self, provenance: &Provenance) -> Result<Origin, Error> {
        origin(provenance, &self.known(&named(provenance)).await?)
    }
}

fn claim_record(row: ClaimRow, claim: Option<Claim>, known: &Known) -> Result<ClaimRecord, Error> {
    let mut record = ClaimRecord {
        schema_version: RECORD_VERSION,
        id: row.claim_id,
        erased: claim.is_none(),
        predicate: PredicateRecord {
            namespace: row.predicate_namespace,
            name: row.predicate_name,
            version: row.predicate_version,
        },
        tx_seq: row.tx_seq,
        recorded_at: row.recorded_at,
        authority: row.authority,
        ..Default::default()
    };
    let Some(claim) = claim else {
        return Ok(record);
    };
    let admission: AdmissionRef = parse("admission reference", &row.admission)?;
    record.subject = Some(SubjectRecord {
        namespace: claim.subject.namespace.as_str().to_owned(),
        kind: claim.subject.kind.as_str().to_owned(),
        key: claim.subject.key.as_str().to_owned(),
    });
    record.value = Some(json("claim value", &claim.value)?);
    record.slot = claim.slot.map(|slot| slot.as_str().to_owned());
    record.epistemic = Some(json("claim stance", &claim.epistemic)?);
    record.valid = Some(parse("valid time", &row.valid_time)?);
    record.source_time = row
        .source_time
        .map(|time| parse("source time", &time))
        .transpose()?;
    record.source_seq = row.source_seq;
    record.sourcing = Some(row.sourcing);
    record.supersession = Some(row.supersession);
    record.admission = Some(AdmissionRecord {
        proposal: admission.proposal.to_string(),
        policy_id: admission.policy_id,
        policy_version: admission.policy_version,
    });
    record.hostile_content = Some(row.hostile_content != 0);
    record.origin_erased = Some(row.origin_erased != 0);
    record.provenance = Some(origin(&claim.provenance, known)?);
    record.record_version = Some(claim.schema_version);
    Ok(record)
}

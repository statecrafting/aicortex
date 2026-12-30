//! Settling which of several findings is kept (spec 045 B-7, D-42).
//!
//! What a report says is never overwritten. A settlement is an event of its own beside
//! the findings, and says which of those that stood is kept, or that none is, and why. A finding that
//! comes later is weighed against the one that was kept, so it can open the conflict
//! again.

use std::collections::BTreeSet;

use aicortex_types::coordination_finding::Finding;
use aicortex_types::{CoordinationEvent, CoordinationKind, CoordinationRole, RequestContent};
use rahi_store::{Statement, Value};
use rahi_types::Error;
use serde::Deserialize;

use crate::coordination_findings::{about, stage_flags};
use crate::coordination_fold::{Presence, Refusal};
use crate::coordination_repo::{Denial, Desk, Earlier, Occurrence, broken, count, read_json};
use crate::coordination_report::{Relation, Reported, Ruling};

/// The most bytes of a reason.
pub const MAX_SETTLING_REASON: usize = 2_000;

/// What a resolver decides.
#[derive(Clone, Copy, Debug)]
pub struct Settling<'a> {
    /// The occurrence, of the kind `observation-corrected`. It names no request, and
    /// supersedes reports of findings that are not kept.
    pub event: &'a CoordinationEvent,
    /// Any finding about the thing. Only what it is about counts.
    pub like: &'a Finding,
    /// The report whose finding is kept, or that none is.
    pub keep: Option<u64>,
    /// The reports of all the findings that stood when the resolver looked.
    pub saw: &'a BTreeSet<u64>,
    /// Why.
    pub reason: &'a str,
    /// All the bytes it arrived in.
    pub original: &'a [u8],
}

impl Desk<'_> {
    pub(crate) async fn settle(
        &self,
        asked: Settling<'_>,
    ) -> Result<Result<Ruling, Denial>, Error> {
        let grants = self.grants().await?;
        if grants.is_empty() && !self.owns_scope() {
            return Ok(Err(Denial::NoGrant));
        }
        if !grants.iter().any(|one| one.is(CoordinationRole::Resolver)) {
            let needs = "a resolver";
            return Ok(Err(Refusal::NotPermitted { needs }.into()));
        }
        let sent = Occurrence {
            event: asked.event,
            findings: &[],
            original: asked.original,
        };
        match self.earlier(sent).await? {
            Earlier::Report { seq, recorded } => {
                return Ok(Ok(Ruling::Repeat(Reported {
                    seq,
                    recorded,
                    repeated: true,
                    relation: Relation::NoRequest,
                })));
            }
            Earlier::Step(_) | Earlier::Other => return Ok(Err(Denial::IdentityConflict)),
            Earlier::Nothing => {}
        }
        if let Err(denial) = self.settles(asked, sent) {
            return Ok(Err(denial));
        }
        let about = about(asked.like)?;
        let stand = self.stand_about(&about).await?;
        let mut saw = BTreeSet::new();
        for report in asked.saw {
            saw.insert(count(*report)?);
        }
        if stand.iter().map(|one| one.seq).collect::<BTreeSet<_>>() != saw {
            return Ok(Err(Denial::OtherFindings));
        }
        let keep = asked.keep.map(count).transpose()?;
        if let Some(keep) = &keep {
            saw.remove(keep);
        }
        if !self.supersedes_only(asked.event, &saw).await? {
            let field = "supersedes";
            return Ok(Err(Denial::Contradiction { field }));
        }
        if self.sender.presence < Presence::Person && self.asks_for_a_person(&about).await? {
            return Ok(Err(Refusal::NeedsPerson.into()));
        }
        let mut txn = self.recorded(sent, None)?;
        // Each row with the next one, and the last with the first.
        let next = stand.iter().cycle().skip(1);
        let rows: Vec<_> = stand
            .iter()
            .zip(next)
            .map(|(one, next)| {
                let kept = Some(one.seq) == keep;
                (one.seq, one.place, next.seq, next.place, i64::from(kept))
            })
            .collect();
        // In one statement, since the rows name each other.
        txn.push(Statement::with_params(
            "INSERT INTO coordination_settlement (scope_id, seq, finding_seq, finding_place,
                 next_seq, next_place, kept, about, reason, original, anchor)
             SELECT ?1, ?2, r.value ->> 0, r.value ->> 1, r.value ->> 2, r.value ->> 3,
                 r.value ->> 4, ?4, ?5, e.original, CASE WHEN r.key = 0 THEN e.original END
             FROM json_each(?3) r JOIN coordination_event e ON e.scope_id = ?1 AND e.seq = ?2",
            vec![
                Value::from(self.scope),
                Value::Integer(self.seq()?),
                Value::from(serde_json::to_string(&rows).map_err(|_| broken())?),
                Value::from(about.as_str()),
                Value::from(asked.reason),
            ],
        ));
        txn.push(Statement::with_params(
            "UPDATE coordination_object SET settlement = object_id
             WHERE scope_id = ?1 AND object_id = (
                 SELECT original FROM coordination_event WHERE scope_id = ?1 AND seq = ?2)",
            vec![Value::from(self.scope), Value::Integer(self.seq()?)],
        ));
        let lost = stand.iter().filter(|one| Some(one.seq) != keep);
        stage_flags(&mut txn, self.scope, lost.map(|one| (one, false)));
        Ok(Ok(Ruling::Write(txn, self.reported(Relation::NoRequest)?)))
    }

    /// What needs no table.
    fn settles(&self, asked: Settling<'_>, sent: Occurrence<'_>) -> Result<(), Denial> {
        let parts = asked.event.payload().parts();
        for (field, wrong) in [
            ("kind", parts.kind != CoordinationKind::ObservationCorrected),
            ("request", parts.request.is_some()),
            ("saw", asked.saw.len() < 2),
            (
                "keep",
                asked.keep.is_some_and(|keep| !asked.saw.contains(&keep)),
            ),
            ("reason", asked.reason.trim().is_empty()),
        ] {
            if wrong {
                return Err(Denial::Contradiction { field });
            }
        }
        if asked.reason.len() > MAX_SETTLING_REASON {
            return Err(Denial::Limit {
                what: "bytes in a reason",
                most: MAX_SETTLING_REASON as u64,
            });
        }
        let said = serde_json::json!([asked.reason, asked.like]);
        self.admitted(sent, Some(said))
    }

    /// Whether every occurrence that the event supersedes is one of `reports`.
    async fn supersedes_only(
        &self,
        event: &CoordinationEvent,
        reports: &BTreeSet<i64>,
    ) -> Result<bool, Error> {
        let reports = serde_json::to_string(reports).map_err(|_| broken())?;
        for named in &event.payload().parts().supersedes {
            let found: Vec<serde::de::IgnoredAny> = self
                .rows(
                    "SELECT seq FROM coordination_event WHERE scope_id = ?1 AND source = ?2
                         AND event_id = ?3 AND seq IN (SELECT value FROM json_each(?4)) LIMIT 1",
                    vec![
                        Value::from(named.source.as_str()),
                        Value::from(named.id.as_str()),
                        Value::from(reports.as_str()),
                    ],
                )
                .await?;
            if found.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a request that one of the standing findings came with names a human
    /// decision, in any of its revisions.
    async fn asks_for_a_person(&self, about: &str) -> Result<bool, Error> {
        #[derive(Deserialize)]
        struct Content {
            content: String,
        }
        let asked: Vec<Content> = self
            .rows(
                "SELECT CAST(o.bytes AS TEXT) AS content FROM coordination_request r
                 JOIN coordination_object o
                     ON o.scope_id = r.scope_id AND o.object_id = r.content
                 WHERE r.scope_id = ?1 AND r.request_id IN (
                     SELECT request_id FROM coordination_finding
                     WHERE scope_id = ?1 AND about = ?2 AND stands = 1)",
                vec![Value::from(about)],
            )
            .await?;
        for one in asked {
            if read_json::<RequestContent>(&one.content)?.needs_human() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

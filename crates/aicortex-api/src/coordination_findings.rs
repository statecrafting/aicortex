//! `/coordination/findings`: what is known, and what was said before (spec 045 B-7,
//! B-8, D-41).
//!
//! The names in a finding were chosen by who sent it, so they leave as every other
//! text of a participant does: normalized and inside an envelope. Outside are the
//! closed words for what was looked at and what it was, times, numbers and the
//! authenticated subject and client.

use aicortex_recall::{
    CoordinationEnvelope, FRAMING_STATEMENT, FRAMING_VERSION, frame_coordination,
};
use aicortex_store::{Attention, Changed, CoordinationFindings, Known, Standing};
use aicortex_types::RequestId;
use aicortex_types::coordination_finding::{
    Aspect, Finding, FindingParts, FindingSubject, UNKNOWN,
};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Response;
use rahi_types::{Error, Sub, UnixSeconds};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::coordination::{Refused, sender};
use crate::coordination_read::{found, named, normalized, query, unstored};
use crate::error::{ApiError, ApiResult};
use crate::router::{Api, Caller};

/// How many a page has when the caller names no number.
const PAGE: u32 = 50;

/// `GET /coordination/findings`: whose, and which part.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingsQuery {
    /// The project of the scope.
    pub project: String,
    /// Its owner; the caller when absent.
    #[serde(default)]
    pub owner: Option<String>,
    /// Only what several findings contradict each other about.
    #[serde(default)]
    pub conflicts: bool,
    /// How many things to skip.
    #[serde(default)]
    pub after: u32,
    /// How many at the most.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// `GET /coordination/findings/history`: about what.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    /// The project of the scope.
    pub project: String,
    /// Its owner; the caller when absent.
    #[serde(default)]
    pub owner: Option<String>,
    /// The subject's host.
    pub host: String,
    /// Its repository.
    pub repository: String,
    /// What it is there.
    pub object: String,
    /// Its id.
    pub id: String,
    /// Which of its properties.
    pub aspect: Aspect,
    /// The commit, for a property of one.
    #[serde(default)]
    pub commit: Option<String>,
    /// How many findings to skip.
    #[serde(default)]
    pub after: u32,
    /// How many at the most.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// One finding.
#[derive(Serialize)]
pub struct FindingOut {
    /// What it says.
    pub value: String,
    /// Whether it stands.
    pub stands: bool,
    /// Who reported it.
    pub by: Sub,
    /// Through which client.
    pub client: Option<String>,
    /// When it was seen, as its sender says.
    pub observed: UnixSeconds,
    /// The number of its report in the scope.
    pub report: u64,
    /// Whether the bytes of that report are gone, and with them what its evidence was.
    pub report_removed: bool,
    /// Whether another sender or client had said the one before it.
    pub follows_another: bool,
    /// Whether its own sender took it back.
    pub corrected: bool,
    /// Whether it came after the settlement that is shown.
    pub after_settlement: bool,
}

/// That a resolver settled what stands.
#[derive(Serialize)]
pub struct SettledOut {
    /// Its number in the scope.
    pub seq: u64,
    /// Who.
    pub by: Sub,
    /// Through which client.
    pub client: Option<String>,
    /// When.
    pub at: UnixSeconds,
    /// The report whose finding was kept, if one was.
    pub kept: Option<u64>,
}

/// What is known about one thing, or was.
#[derive(Serialize)]
pub struct KnownOut {
    /// Which property it is.
    pub aspect: &'static str,
    /// The commit that it holds for.
    pub commit: Option<String>,
    /// Whether several stand that contradict each other.
    pub conflict: bool,
    /// The last settlement, for who sees all that it was about. A conflict that it does not end was opened after it.
    pub settled: Option<SettledOut>,
    /// The findings.
    pub findings: Vec<FindingOut>,
    /// The subject, the reason of the settlement, and by report its source and id, the
    /// run, the evidence and its assessment.
    pub said: CoordinationEnvelope,
}

/// A page of what is known.
#[derive(Serialize)]
pub struct FindingsResponse {
    /// The version of the framing sentence.
    pub framing_version: u32,
    /// The framing sentence, ahead of every envelope.
    pub framing: &'static str,
    /// The things.
    pub known: Vec<KnownOut>,
}

/// Evidence of a request that is no longer what is known.
#[derive(Serialize)]
pub struct ChangedOut {
    /// The request.
    pub request: RequestId,
    /// What came with it.
    pub was: KnownOut,
    /// What stands now.
    pub now: KnownOut,
}

/// The part of the inbox that is about evidence.
#[derive(Serialize)]
pub struct AttentionOut {
    /// What several findings contradict each other about.
    pub conflicts: Vec<KnownOut>,
    /// How many more of these there are.
    pub omitted_conflicts: u64,
    /// Evidence that came with a request of this inbox and changed since.
    pub changed: Vec<ChangedOut>,
    /// How many more of these there are.
    pub omitted_changed: u64,
}

/// One thing with the findings about it, of which there is at least one.
fn thing(all: Vec<Standing>) -> Result<KnownOut, Error> {
    let Some(first) = all.first() else {
        return Err(Error::Integrity("nothing is known of a thing".to_owned()));
    };
    let parts = first.finding.parts();
    let reports: Vec<_> = all
        .iter()
        .map(|one| {
            let said = one.finding.parts();
            json!({
                "report": one.report,
                "event": one.event,
                "run": one.run,
                "evidence": said.evidence,
                "assessment": said.assessment,
            })
        })
        .collect();
    let settled = first.settled.clone();
    let said = normalized(json!({
        "subject": parts.subject,
        "settled": settled.as_ref().map(|one| &one.reason),
        "reports": reports,
    }));
    let said = frame_coordination(&format!("report-{}", first.report), &said)
        .map_err(|error| Error::Integrity(format!("a finding does not frame: {error}")))?;
    Ok(KnownOut {
        aspect: parts.aspect.label(),
        commit: parts.commit.clone(),
        conflict: all.iter().filter(|one| one.stands).count() > 1,
        settled: settled.as_ref().map(|one| SettledOut {
            seq: one.seq,
            by: one.by.clone(),
            client: one.client.clone(),
            at: one.at,
            kept: one.kept,
        }),
        said,
        findings: all
            .into_iter()
            .map(|one| FindingOut {
                value: one.finding.parts().value.clone(),
                stands: one.stands,
                by: one.by,
                client: one.client,
                observed: one.observed,
                report: one.report,
                report_removed: one.report_removed,
                follows_another: one.follows_another,
                corrected: one.corrected,
                after_settlement: settled.as_ref().is_some_and(|it| one.report > it.seq),
            })
            .collect(),
    })
}

fn things(all: Vec<Known>) -> Result<Vec<KnownOut>, Error> {
    all.into_iter().map(|one| thing(one.findings)).collect()
}

/// What the inbox shows of it.
pub(crate) fn waits(all: Attention) -> Result<AttentionOut, Error> {
    let left_out = |all: u64, shown: usize| all.saturating_sub(shown as u64);
    let changed = |one: Changed| {
        Ok(ChangedOut {
            request: one.request,
            was: thing(vec![one.was])?,
            now: thing(one.now.findings)?,
        })
    };
    Ok(AttentionOut {
        omitted_conflicts: left_out(all.all_conflicts, all.conflicts.len()),
        conflicts: things(all.conflicts)?,
        omitted_changed: left_out(all.all_changed, all.changed.len()),
        changed: all
            .changed
            .into_iter()
            .map(changed)
            .collect::<Result<_, Error>>()?,
    })
}

fn page(known: Vec<KnownOut>) -> Response {
    unstored(Json(FindingsResponse {
        framing_version: FRAMING_VERSION,
        framing: FRAMING_STATEMENT,
        known,
    }))
}

/// A finding that says nothing, about what others are about.
pub(crate) fn like(
    subject: FindingSubject,
    aspect: Aspect,
    commit: Option<String>,
) -> ApiResult<Finding> {
    Finding::new(FindingParts {
        subject,
        aspect,
        value: UNKNOWN.to_owned(),
        commit,
        evidence: vec![],
        assessment: None,
    })
    .map_err(|_| ApiError::invalid("nothing can be found about such a subject"))
}

/// `GET /coordination/findings`: what stands, of what the caller sees.
///
/// # Errors
///
/// 400 for a malformed query, 404 without a grant in the scope.
pub async fn findings(
    State(api): State<Api>,
    caller: Caller,
    asked: Result<Query<FindingsQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let asked = query(asked)?;
    let scope = named(&caller, asked.project, asked.owner)?;
    let by = sender(&caller);
    let read = CoordinationFindings::known(
        api.app.store(),
        &scope,
        &by,
        asked.conflicts,
        asked.after,
        asked.limit.unwrap_or(PAGE),
    );
    Ok(page(things(found(read.await?)?)?))
}

/// `GET /coordination/findings/history`: everything that was found about one thing,
/// the latest report first, of what the caller sees. No thing, when it sees nothing.
///
/// # Errors
///
/// As [`findings`].
pub async fn history(
    State(api): State<Api>,
    caller: Caller,
    asked: Result<Query<HistoryQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let asked = query(asked)?;
    let scope = named(&caller, asked.project, asked.owner)?;
    let subject = FindingSubject {
        host: asked.host,
        repository: asked.repository,
        object: asked.object,
        id: asked.id,
    };
    let like = like(subject, asked.aspect, asked.commit)?;
    let by = sender(&caller);
    let read = CoordinationFindings::history(
        api.app.store(),
        &scope,
        &by,
        &like,
        asked.after,
        asked.limit.unwrap_or(PAGE),
    );
    let all = found(read.await?)?;
    let known = if all.is_empty() {
        vec![]
    } else {
        vec![thing(all)?]
    };
    Ok(page(known))
}

//! `GET /coordination/requests/{id}/handbacks`: what came back for a request (spec 045
//! B-7, B-9, D-51).
//!
//! A handback is the word of who sent it, and stays inside the envelope of 019 as every
//! other text of a participant does. What somebody else verified is beside it, and comes
//! from their own report and never from the handback.

use aicortex_recall::{
    CoordinationEnvelope, FRAMING_STATEMENT, FRAMING_VERSION, frame_coordination,
};
use aicortex_store::{CoordinationReader, HandedBack, WorkReport};
use aicortex_types::RequestId;
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use rahi_types::{Error, Sub, UnixSeconds};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::coordination::{Refused, is_uuid, sender};
use crate::coordination_read::{found, named, normalized, query, unstored};
use crate::error::ApiError;
use crate::router::{Api, Caller};

/// How many a page has when the caller names no number.
const PAGE: u32 = 20;

/// `GET /coordination/requests/{id}/handbacks`: in which scope, and which part.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandbacksQuery {
    /// The project of the scope.
    pub project: String,
    /// Its owner; the caller when absent.
    #[serde(default)]
    pub owner: Option<String>,
    /// Only what was recorded after this number.
    #[serde(default)]
    pub after: u64,
    /// How many at the most.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// What somebody else than the sender verified of a commit that a handback names.
#[derive(Serialize)]
pub struct VerifiedOut {
    /// The number of the report that says so.
    pub report: u64,
    /// Who reported it.
    pub by: Sub,
    /// Through which client.
    pub client: Option<String>,
    /// The commit.
    pub commit: Option<String>,
    /// `pass` or `fail`.
    pub value: String,
}

/// One report of work.
#[derive(Serialize)]
pub struct WorkReportOut {
    /// Its number in the scope.
    pub report: u64,
    /// The revision that it answers.
    pub revision: u32,
    /// Who sent it.
    pub by: Sub,
    /// Through which client.
    pub client: Option<String>,
    /// When it was recorded.
    pub recorded: UnixSeconds,
    /// Whether it moved the request.
    pub step: bool,
    /// Whether it is history of an archive, by whoever imported it.
    pub archived: bool,
    /// Whether it has a handback: `given`, `none`, `removed` when its bytes are gone, or
    /// `unreadable`.
    pub handback: &'static str,
    /// What others verified. Without any, the handback is only reported.
    pub verified: Vec<VerifiedOut>,
    /// Whether there is more of that.
    pub more_verified: bool,
    /// The source and id of the event, the handback, and by report who verified.
    pub said: CoordinationEnvelope,
}

/// A page of what came back.
#[derive(Serialize)]
pub struct HandbacksResponse {
    /// The version of the framing sentence.
    pub framing_version: u32,
    /// The framing sentence, ahead of every envelope.
    pub framing: &'static str,
    /// The request.
    pub request: RequestId,
    /// The reports of work, in the order they were recorded.
    pub reports: Vec<WorkReportOut>,
    /// Where to read on, when there are more.
    pub next: Option<u64>,
}

fn shown(one: WorkReport) -> Result<WorkReportOut, Error> {
    let (label, handback) = match &one.handback {
        HandedBack::Given(handback) => ("given", Some(handback)),
        HandedBack::None => ("none", None),
        HandedBack::Removed => ("removed", None),
        HandedBack::Unreadable => ("unreadable", None),
    };
    let verifiers: Vec<_> = one
        .verified
        .iter()
        .map(|it| {
            let parts = it.finding.parts();
            json!({
                "report": it.report,
                "subject": parts.subject,
                "verifier": parts.assessment.as_ref().map(|one| &one.verifier),
            })
        })
        .collect();
    let said = normalized(json!({
        "event": one.event,
        "handback": handback,
        "verified": verifiers,
    }));
    let said = frame_coordination(&format!("report-{}", one.seq), &said)
        .map_err(|error| Error::Integrity(format!("a handback does not frame: {error}")))?;
    let verified = one.verified.into_iter().map(|it| VerifiedOut {
        report: it.report,
        by: it.by,
        client: it.client,
        commit: it.finding.parts().commit.clone(),
        value: it.finding.parts().value.clone(),
    });
    Ok(WorkReportOut {
        report: one.seq,
        revision: one.revision,
        by: one.by,
        client: one.client,
        recorded: one.recorded,
        step: one.step,
        archived: one.archived,
        handback: label,
        verified: verified.collect(),
        more_verified: one.more_verified,
        said,
    })
}

/// `GET /coordination/requests/{id}/handbacks`: the reports of work about a request, with
/// what came back in each, for whoever sees the request. It delivers nothing.
///
/// # Errors
///
/// 400 for a malformed query, 404 for a request that the caller does not see, and 410 when
/// what it says was erased.
pub async fn handbacks(
    State(api): State<Api>,
    caller: Caller,
    Path(id): Path<String>,
    asked: Result<Query<HandbacksQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let asked = query(asked)?;
    let request = is_uuid(&id)
        .then(|| RequestId::new(id).ok())
        .flatten()
        .ok_or_else(ApiError::request_id)?;
    let scope = named(&caller, asked.project, asked.owner)?;
    if i64::try_from(asked.after).is_err() {
        return Err(ApiError::invalid("after is larger than the number of any report").into());
    }
    let by = sender(&caller);
    let read = CoordinationReader::handbacks(
        api.app.store(),
        &scope,
        &by,
        &request,
        asked.after,
        asked.limit.unwrap_or(PAGE),
    );
    let page = found(read.await?)?;
    let next = page.reports.last().map(|one| one.seq).filter(|_| page.more);
    let reports = page.reports.into_iter().map(shown);
    Ok(unstored(Json(HandbacksResponse {
        framing_version: FRAMING_VERSION,
        framing: FRAMING_STATEMENT,
        request,
        reports: reports.collect::<Result<_, _>>()?,
        next,
    })))
}

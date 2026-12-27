//! `/working` and `/agents`: the notes agents leave each other, and which
//! agents are about (spec 035 B-1, B-5 to B-8, D-12).
//!
//! An agent is the client that presented the token (B-1). A note says who wrote
//! it by that client id and never by a name in the request, and it is an
//! assertion whatever it says.
//!
//! Only these routes and the claim routes reach a working scope: the scope of
//! every other route is one of the three durable kinds.

use aicortex_gate::rules::SecretRules;
use aicortex_gate::{Candidate, Origin, Verdict, secrets};
use aicortex_recall::{EnvelopeInput, FramedMemories, frame_memories};
use aicortex_store::claims_repo::WorkClaimRepo;
use aicortex_store::working_repo::{DEFAULT_SECS, WorkingRepo};
use aicortex_types::{Actor, ActorKind, AgentOrigin, MemoryId, MemoryKind, Scope, WorkKey};
use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use rahi_store::TxnBuilder;
use rahi_types::{Error, Sub, UnixSeconds};
use serde::{Deserialize, Serialize};

use crate::capture::{now, parts, refuse};
use crate::claims;
use crate::dto::{CandidateIn, ClaimRef, ScopeRef};
use crate::error::{ApiError, ApiResult};
use crate::router::{Api, Caller};

/// How far back `GET /agents` looks, in seconds: as long as a note can live.
pub const ACTIVE_SECS: u64 = 86_400;

/// The longest model name a note carries, in bytes.
pub const MAX_MODEL_BYTES: usize = 64;

/// `POST /working`: one note.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteRequest {
    /// The name of the piece of work, which the agents agree on.
    pub work: String,
    /// What to tell the others.
    pub text: String,
    /// What kind of note it is; an observation when absent.
    #[serde(default)]
    pub kind: Option<MemoryKind>,
    /// The model that wrote it, when the client says.
    #[serde(default)]
    pub model: Option<String>,
    /// How long it lives, in seconds; an hour when absent, a day at the most.
    #[serde(default)]
    pub seconds: Option<u32>,
    /// The claim it is written under; unchecked when absent.
    #[serde(default)]
    pub claim: Option<ClaimRef>,
}

/// The answer to `POST /working`.
#[derive(Debug, Serialize)]
pub struct Posted {
    /// The note.
    pub id: MemoryId,
    /// The first second it is gone.
    pub expires: UnixSeconds,
}

/// Which work `GET /working` and `DELETE /working/{id}` are about.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkQuery {
    /// The name of the piece of work.
    pub work: String,
}

/// `GET /working`: the live notes, newest first.
#[derive(Serialize)]
pub struct NotesResponse {
    /// The framing statement and the envelopes, as 019 serializes them.
    #[serde(flatten)]
    pub framed: FramedMemories,
    /// Who wrote each note and until when it lives, in envelope order.
    pub items: Vec<NoteMeta>,
}

/// The bare fields of one note.
#[derive(Debug, Serialize)]
pub struct NoteMeta {
    /// The note.
    pub id: MemoryId,
    /// The client that wrote it.
    pub agent: String,
    /// The model that wrote it, when the client said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// When it was written.
    pub posted: UnixSeconds,
    /// The first second it is gone.
    pub expires: UnixSeconds,
}

/// The scope `GET /agents` or `GET /claims` is about: a piece of work, or a durable scope.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsQuery {
    /// The name of the piece of work, and then nothing else.
    #[serde(default)]
    pub work: Option<String>,
    /// `personal` (the default), `project`, or `shared`.
    #[serde(default)]
    pub scope: Option<String>,
    /// The project key.
    #[serde(default)]
    pub project: Option<String>,
    /// The share key.
    #[serde(default)]
    pub share: Option<String>,
    /// The owning subject; the caller when absent.
    #[serde(default)]
    pub owner: Option<String>,
}

impl AgentsQuery {
    /// The scope this names, if `caller` can reach it.
    pub(crate) fn resolve(self, caller: &Sub) -> ApiResult<Scope> {
        let named = self.scope.is_some()
            || self.project.is_some()
            || self.share.is_some()
            || self.owner.is_some();
        let durable = named.then(|| ScopeRef {
            kind: self.scope.unwrap_or_else(|| "personal".to_owned()),
            project: self.project,
            share: self.share,
            owner: self.owner,
        });
        scope_of(caller, self.work.as_deref(), durable)
    }
}

/// `GET /agents`: who has been active in the scope, latest first.
#[derive(Debug, Serialize)]
pub struct AgentsResponse {
    /// The agents.
    pub agents: Vec<AgentOut>,
}

/// One agent and when it last did something.
#[derive(Debug, Serialize)]
pub struct AgentOut {
    /// The client id.
    pub agent: String,
    /// When it last took or renewed a claim, or wrote a note.
    pub last_active: UnixSeconds,
}

/// The caller's working scope named `work`.
pub(crate) fn working(caller: &Sub, work: &str) -> ApiResult<Scope> {
    let work = WorkKey::new(work).map_err(|_| ApiError::invalid("that is no name of a work"))?;
    Ok(Scope::working(caller.clone(), work))
}

/// The scope a request names: a piece of work or a durable scope, not both.
pub(crate) fn scope_of(
    caller: &Sub,
    work: Option<&str>,
    durable: Option<ScopeRef>,
) -> ApiResult<Scope> {
    match (work, durable) {
        (Some(_), Some(_)) => Err(ApiError::invalid(
            "a request names a work or a scope, not both",
        )),
        (Some(work), None) => working(caller, work),
        (None, durable) => durable.unwrap_or_else(ScopeRef::personal).resolve(caller),
    }
}

fn query<T>(query: Result<Query<T>, QueryRejection>) -> ApiResult<T> {
    query
        .map(|Query(value)| value)
        .map_err(|_| ApiError::invalid("the query is not one this route takes"))
}

/// A model name is a short label. The write gate judges a note's text alone, so
/// nothing longer or freer may come in beside it, and nothing a secret detector
/// knows.
fn model(name: Option<String>, rules: &SecretRules) -> ApiResult<Option<String>> {
    let label = |byte: u8| byte.is_ascii_alphanumeric() || b"._:/@-".contains(&byte);
    match name {
        Some(name)
            if name.is_empty()
                || name.len() > MAX_MODEL_BYTES
                || !name.bytes().all(label)
                || secrets::scan(&name, rules).is_some() =>
        {
            Err(ApiError::invalid(format!(
                "a model name is 1 to {MAX_MODEL_BYTES} letters, digits and ._:/@-"
            )))
        }
        name => Ok(name),
    }
}

/// `POST /working`: 201 with the note's id and its end.
///
/// # Errors
///
/// 400 for a malformed request, 403 for a caller that is no client, 409 for a
/// lost claim, 422 for what the write gate does not admit without reserve, 429
/// when the scope holds as many notes as it may.
pub async fn post(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> ApiResult<(StatusCode, Json<Posted>)> {
    let request: NoteRequest = claims::body(&bytes)?;
    let scope = working(caller.sub(), &request.work)?;
    let agent = claims::holder(&caller)?;
    let at = now();
    let candidate = CandidateIn {
        kind: request.kind.unwrap_or(MemoryKind::Observation),
        text: request.text,
        title: None,
        source: None,
        captured_at: None,
    };
    let mut parts = parts(&caller, &scope, &candidate, at)?;
    let origin = AgentOrigin {
        client: Some(agent.as_str().to_owned()),
        model: model(request.model, &api.gate.rules().secrets)?,
    };
    parts.actor = Actor::agent(agent, origin);
    let candidate = Candidate::new(parts, Origin::Authenticated);
    let verdict = api.gate.evaluate(&candidate);
    crate::verdicts::count(&verdict);
    let admitted = match verdict {
        Verdict::Admit(admitted) => admitted,
        // Nobody reviews a note that is gone tomorrow, so what the gate would
        // hold for a person is refused here.
        Verdict::Quarantine(_, reason) | Verdict::Refuse(reason) => {
            refuse(&api, &caller, &candidate, &reason).await?;
            return Err(ApiError::refused(&reason));
        }
    };
    let claim = request.claim.as_ref();
    let secs = request.seconds.unwrap_or(DEFAULT_SECS);
    let mut txn = TxnBuilder::new();
    claims::guard(&mut txn, &caller, &scope, claim)?;
    let posted = WorkingRepo::post(api.app.store(), txn, &admitted, secs, at).await;
    if !claims::told(&api, posted, &caller, &scope, claim).await? {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_notes",
            "this work holds as many notes as it may; delete one or let one expire",
        ));
    }
    let posted = Posted {
        id: admitted.memory().id,
        expires: UnixSeconds::new(at.get().saturating_add(u64::from(secs))),
    };
    Ok((StatusCode::CREATED, Json(posted)))
}

/// `GET /working`: the live notes of one piece of work, enveloped (019).
///
/// # Errors
///
/// 400 for a malformed query.
pub async fn list(
    State(api): State<Api>,
    caller: Caller,
    request: Result<Query<WorkQuery>, QueryRejection>,
) -> ApiResult<Json<NotesResponse>> {
    let scope = working(caller.sub(), &query(request)?.work)?;
    let notes = WorkingRepo::live(api.app.store(), &scope, now()).await?;
    let framed = frame_memories(
        notes
            .iter()
            .map(|note| EnvelopeInput::new(&note.memory, false)),
    )
    .map_err(|error| Error::Integrity(format!("a note does not serialize: {error}")))?;
    let items = notes
        .iter()
        .map(|note| NoteMeta {
            id: note.memory.id,
            agent: note.memory.actor.id.as_str().to_owned(),
            model: match &note.memory.actor.kind {
                ActorKind::Agent { origin } => origin.model.clone(),
                _ => None,
            },
            posted: note.memory.created,
            expires: note.expires,
        })
        .collect();
    Ok(Json(NotesResponse { framed, items }))
}

/// `DELETE /working/{id}`: 204 when the note went by this request.
///
/// # Errors
///
/// 400 for a malformed request, 404 when the work holds no such note.
pub async fn remove(
    State(api): State<Api>,
    caller: Caller,
    Path(id): Path<String>,
    request: Result<Query<WorkQuery>, QueryRejection>,
) -> ApiResult<StatusCode> {
    let scope = working(caller.sub(), &query(request)?.work)?;
    let id = id
        .parse()
        .map_err(|_| ApiError::invalid("that is no note id"))?;
    if WorkingRepo::remove(api.app.store(), &scope, id).await? {
        return Ok(StatusCode::NO_CONTENT);
    }
    Err(ApiError::not_found())
}

/// `GET /agents`: the agents active in a scope within [`ACTIVE_SECS`], by their
/// claims and their notes (B-1). A claim names only who took it last.
///
/// # Errors
///
/// 400 for a malformed query.
pub async fn agents(
    State(api): State<Api>,
    caller: Caller,
    request: Result<Query<AgentsQuery>, QueryRejection>,
) -> ApiResult<Json<AgentsResponse>> {
    let scope = query(request)?.resolve(caller.sub())?;
    let since = UnixSeconds::new(now().get().saturating_sub(ACTIVE_SECS));
    let agents = WorkClaimRepo::agents(api.app.store(), &scope, since).await?;
    Ok(Json(AgentsResponse {
        agents: agents
            .into_iter()
            .map(|(agent, last_active)| AgentOut { agent, last_active })
            .collect(),
    }))
}

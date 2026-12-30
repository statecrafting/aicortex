//! `/coordination`: what waits for a caller, what it sent, and one request with its
//! text (spec 045 B-8, D-32).
//!
//! What participants wrote, the names that they chose included, is normalized as
//! 013 B-8 says and leaves only inside the envelope of 019, after its framing
//! sentence. What is outside an envelope is an id, a number, a time, a state or an
//! authenticated subject.

use std::num::NonZeroU32;

use aicortex_gate::normalize;
use aicortex_recall::{
    CoordinationEnvelope, FRAMING_STATEMENT, FRAMING_VERSION, frame_coordination,
};
use aicortex_store::{CoordinationReader, Read, RequestView, Snapshot, attention};
use aicortex_types::{CoordinationRole, RequestContent, RequestId, RequestRef, Scope, WorkState};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::capture::now;
use crate::coordination::{Refused, is_uuid, scope_of, sender};
use crate::coordination_findings::{AttentionOut, waits};
use crate::dto::ScopeRef;
use crate::error::{ApiError, ApiResult};
use crate::router::{Api, Caller};
use crate::scopes::ApiScope;

/// `GET /coordination/inbox` and `/outbox`: whose view, and which part of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewQuery {
    /// The project of the scope.
    pub project: String,
    /// Its owner; the caller when absent.
    #[serde(default)]
    pub owner: Option<String>,
    /// The name by which this reader confirms what it applied.
    pub consumer: String,
    /// Only requests to this repository.
    #[serde(default)]
    pub repository: Option<String>,
    /// Only requests whose work stands here.
    #[serde(default)]
    pub work: Option<String>,
    /// Only requests that are here for the caller in this role.
    #[serde(default)]
    pub role: Option<CoordinationRole>,
    /// Only requests in this revision.
    #[serde(default)]
    pub revision: Option<NonZeroU32>,
    /// Only requests that are due before this time.
    #[serde(default)]
    pub due: Option<UnixSeconds>,
    /// Only requests that are blocked or wait for another, or only the others.
    #[serde(default)]
    pub blocked: Option<bool>,
    /// Only requests that another one waits for, or only the others.
    #[serde(default)]
    pub blocking: Option<bool>,
    /// Only requests that this tool wrote, by its own word.
    #[serde(default)]
    pub producer: Option<String>,
}

impl ViewQuery {
    /// Whether every filter on the request itself lets it through.
    fn lets(&self, work: Option<WorkState>, one: &RequestView) -> bool {
        let to = |name: &String| one.deliveries.iter().any(|to| to.repository == *name);
        work.is_none_or(|work| one.work == work)
            && self.repository.as_ref().is_none_or(to)
            && self.revision.is_none_or(|it| one.request.revision == it)
            && self
                .due
                .is_none_or(|due| one.deadline.is_some_and(|by| by < due))
            && self.blocked.is_none_or(|it| one.blocked == it)
            && self.blocking.is_none_or(|it| one.blocking == it)
            && (self.producer.is_none() || one.producer == self.producer)
    }
}

/// `GET /coordination/requests/{id}`: which revision, in which scope.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FetchQuery {
    /// The project of the scope.
    pub project: String,
    /// Its owner; the caller when absent.
    #[serde(default)]
    pub owner: Option<String>,
    /// The revision.
    pub revision: NonZeroU32,
}

/// Why a request is in a view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    /// The caller is a recipient of it.
    Work,
    /// Its work is reported and the caller holds a resolver's grant. Where a person
    /// has to decide, resolving it still asks for one (D-34).
    Decide,
    /// The caller wrote its current revision.
    Sent,
}

impl Part {
    /// In which role the request is there for the caller.
    const fn role(self) -> CoordinationRole {
        match self {
            Self::Work => CoordinationRole::Recipient,
            Self::Decide => CoordinationRole::Resolver,
            Self::Sent => CoordinationRole::Owner,
        }
    }
}

/// Where one recipient stands.
#[derive(Debug, Serialize)]
pub struct DeliveryOut {
    /// Its position in the request.
    pub recipient: usize,
    /// Whether the caller stands for it.
    pub mine: bool,
    /// The state.
    pub state: &'static str,
    /// Since when.
    pub changed: UnixSeconds,
    /// How often its recipients were woken again.
    pub attempts: u32,
    /// Whether nobody is woken for it any more.
    pub dead: bool,
}

/// One revision of a request.
#[derive(Serialize)]
pub struct RequestOut {
    /// Which.
    pub request: RequestRef,
    /// Its version.
    pub version: u64,
    /// Where the work stands.
    pub work: &'static str,
    /// Who wrote this revision.
    pub by: Sub,
    /// Who took the work.
    pub assignee: Option<Sub>,
    /// When this revision was recorded.
    pub created: UnixSeconds,
    /// When it last moved.
    pub changed: UnixSeconds,
    /// By when it asks for the result.
    pub deadline: Option<UnixSeconds>,
    /// Whether its work is blocked, or it waits for a request that the caller does not
    /// see resolved.
    pub blocked: bool,
    /// Whether an open request that the caller sees waits for it.
    pub blocking: bool,
    /// Its recipients, as far as the caller may see them.
    pub deliveries: Vec<DeliveryOut>,
    /// The conversation, the repositories and, when it was asked for, the content.
    pub said: CoordinationEnvelope,
}

/// One request in a view, and why it is there.
#[derive(Serialize)]
pub struct ViewItem {
    /// Why.
    pub part: Part,
    /// The request.
    #[serde(flatten)]
    pub request: RequestOut,
}

/// The inbox or the outbox.
#[derive(Serialize)]
pub struct ViewResponse {
    /// The version of the framing sentence.
    pub framing_version: u32,
    /// The framing sentence, ahead of every envelope.
    pub framing: &'static str,
    /// The scope as an event has to name it.
    pub scope: String,
    /// The requests, in the order they were written.
    pub requests: Vec<ViewItem>,
    /// How many other open requests the caller may see, which this view or its
    /// filters leave out.
    pub omitted: usize,
    /// The place at which all this was so.
    pub position: String,
    /// In the inbox, what waits for the caller besides requests. The filters do not
    /// narrow it.
    #[serde(flatten)]
    pub attention: Option<AttentionOut>,
}

/// One request with its text.
#[derive(Serialize)]
pub struct FetchResponse {
    /// The version of the framing sentence.
    pub framing_version: u32,
    /// The framing sentence, ahead of every envelope.
    pub framing: &'static str,
    /// The request.
    #[serde(flatten)]
    pub request: RequestOut,
}

pub(crate) fn query<T>(query: Result<Query<T>, QueryRejection>) -> ApiResult<T> {
    query
        .map(|Query(value)| value)
        .map_err(|_| ApiError::invalid("the query is not one this route takes"))
}

pub(crate) fn named(caller: &Caller, project: String, owner: Option<String>) -> ApiResult<Scope> {
    let scope = ScopeRef {
        kind: "project".to_owned(),
        project: Some(project),
        share: None,
        owner,
    };
    scope_of(scope, caller.sub())
}

pub(crate) fn found<T>(read: Read<T>) -> Result<T, Refused> {
    match read {
        Read::Found(found) => Ok(found),
        Read::Refused(denial) => Err(denial.into()),
        Read::Reset { watermark } => Err(Refused::new(
            StatusCode::CONFLICT,
            "position_reset",
            "this position cannot be read on from; a view gives a new one",
        )
        .with("watermark", watermark)),
    }
}

/// Whether the caller may read all of a scope's coordination: its token permits reading
/// it, and it sees the whole scope (D-27). A scope without any has none to read.
///
/// # Errors
///
/// The store's error.
pub async fn reads_all(api: &Api, caller: &Caller, scope: &Scope) -> ApiResult<bool> {
    let permitted = caller.holds(ApiScope::CoordinationRead);
    let by = sender(caller);
    Ok(permitted && CoordinationReader::sees_all(api.app.store(), scope, &by).await?)
}

/// The same value with every text in it normalized (013 B-8).
pub(crate) fn normalized(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(normalize::text(&text)),
        Value::Array(items) => items.into_iter().map(normalized).collect(),
        Value::Object(fields) => fields
            .into_iter()
            .map(|(name, value)| (name, normalized(value)))
            .collect(),
        other => other,
    }
}

fn shown(view: RequestView, content: Option<&RequestContent>) -> Result<RequestOut, Error> {
    let broken =
        |error: serde_json::Error| Error::Integrity(format!("a request does not frame: {error}"));
    let repositories: Vec<_> = view
        .deliveries
        .iter()
        .map(|one| json!({ "recipient": one.recipient, "repository": one.repository }))
        .collect();
    let mut said = json!({
        "conversation": view.conversation.as_str(),
        "recipients": repositories,
    });
    if let (Some(fields), Some(content)) = (said.as_object_mut(), content) {
        let content = serde_json::to_value(content).map_err(broken)?;
        fields.insert("content".to_owned(), content);
    }
    let said = frame_coordination(view.request.id.as_str(), &normalized(said)).map_err(broken)?;
    Ok(RequestOut {
        version: view.version,
        work: view.work.label(),
        by: view.by,
        assignee: view.assignee,
        created: view.created,
        changed: view.changed,
        deadline: view.deadline,
        blocked: view.blocked,
        blocking: view.blocking,
        deliveries: view
            .deliveries
            .into_iter()
            .map(|one| DeliveryOut {
                recipient: one.recipient,
                mine: one.mine,
                state: one.state.label(),
                changed: one.changed,
                attempts: one.attempts,
                dead: one.dead,
            })
            .collect(),
        request: view.request,
        said,
    })
}

/// The requests of a snapshot that `part` puts into a view.
async fn view(
    api: &Api,
    caller: &Caller,
    asked: ViewQuery,
    waits_too: bool,
    parts: impl Fn(&RequestView, bool) -> [Option<Part>; 2],
) -> Result<Response, Refused> {
    let work = asked
        .work
        .as_ref()
        .map(|work| work.parse::<WorkState>())
        .transpose()
        .map_err(|_| ApiError::invalid("work is not a state of a request"))?;
    let scope = named(caller, asked.project.clone(), asked.owner.clone())?;
    let by = sender(caller);
    let read = CoordinationReader::snapshot(api.app.store(), &scope, &by, &asked.consumer).await?;
    let Snapshot {
        requests,
        resolves,
        position,
    } = found(read)?;
    let all = requests.len();
    let mut shows = Vec::new();
    for request in requests {
        let wanted = asked.lets(work, &request);
        let mut parts = parts(&request, resolves).into_iter().flatten();
        let part = parts.find(|part| asked.role.is_none_or(|role| part.role() == role));
        if let Some(part) = part.filter(|_| wanted) {
            let request = shown(request, None)?;
            shows.push(ViewItem { part, request });
        }
    }
    // Read after the position, so a report that comes between is in the changes too.
    let attention = if waits_too {
        let all = attention(api.app.store(), &scope, &by).await?;
        Some(waits(found(all)?)?)
    } else {
        None
    };
    let told = ViewResponse {
        framing_version: FRAMING_VERSION,
        framing: FRAMING_STATEMENT,
        scope: aicortex_store::ScopeId::of(&scope).as_str().to_owned(),
        omitted: all.saturating_sub(shows.len()),
        requests: shows,
        position: position.to_string(),
        attention,
    };
    Ok(unstored(Json(told)))
}

/// An answer that no intermediary keeps.
pub(crate) fn unstored(answer: impl IntoResponse) -> Response {
    let mut response = answer.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `GET /coordination/inbox`: the open requests that wait for the caller, to work on
/// or to decide, with the conflicts and the changed evidence that do.
///
/// # Errors
///
/// 400 for a malformed query, 404 without a grant in the scope.
pub async fn inbox(
    State(api): State<Api>,
    caller: Caller,
    asked: Result<Query<ViewQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let part = |request: &RequestView, resolves: bool| {
        let mine = request.deliveries.iter().any(|one| one.mine);
        let decides = resolves && request.work == WorkState::Reported;
        [mine.then_some(Part::Work), decides.then_some(Part::Decide)]
    };
    view(&api, &caller, query(asked)?, true, part).await
}

/// `GET /coordination/outbox`: the open requests that the caller sent, and where
/// each recipient stands.
///
/// # Errors
///
/// As [`inbox`].
pub async fn outbox(
    State(api): State<Api>,
    caller: Caller,
    asked: Result<Query<ViewQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let me = caller.sub().clone();
    let part = |request: &RequestView, _| [(request.by == me).then_some(Part::Sent), None];
    view(&api, &caller, query(asked)?, false, part).await
}

/// `GET /coordination/requests/{id}`: one revision with its text. Handing it to a
/// recipient is what delivers it (D-28).
///
/// # Errors
///
/// As [`inbox`]; 410 when what it says was erased.
pub async fn fetch(
    State(api): State<Api>,
    caller: Caller,
    Path(id): Path<String>,
    asked: Result<Query<FetchQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let asked = query(asked)?;
    let id = is_uuid(&id)
        .then(|| RequestId::new(id).ok())
        .flatten()
        .ok_or_else(ApiError::request_id)?;
    let scope = named(&caller, asked.project, asked.owner)?;
    let request = RequestRef {
        id,
        revision: asked.revision,
    };
    let by = sender(&caller);
    let read = CoordinationReader::fetch(api.app.store(), &scope, &by, &request, now()).await?;
    let fetched = found(read)?;
    Ok(unstored(Json(FetchResponse {
        framing_version: FRAMING_VERSION,
        framing: FRAMING_STATEMENT,
        request: shown(fetched.view, Some(&fetched.content))?,
    })))
}

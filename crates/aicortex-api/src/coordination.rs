//! `/coordination`: submitting requests and the steps they take (spec 045 B-2,
//! B-3, B-8).
//!
//! The token's scope lets a client reach these routes. What it may do there is
//! decided by the grants of the coordination scope, in the store. A submission is
//! compared with a repeat by all the bytes of its body.
//!
//! A request id is a UUID. A refusal has a code of its own and does not repeat what
//! a request asks for.

use aicortex_store::{
    Action, Asked, CoordinationRepo, Denial, Disposition, Expected, Presence, Receipt, Refusal,
    Sender, Submission, Submitted,
};
use aicortex_types::coordination_handback::Handback;
use aicortex_types::{
    COORDINATION_SCHEMA, COORDINATION_SPEC_VERSION, CoordinationEvent, CoordinationKind,
    ProjectKey, RequestContent, RequestId, RequestRef, Scope,
};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::capture::now;
use crate::dto::ScopeRef;
use crate::error::{ApiError, ApiResult, PROBLEM_JSON, Problem};
use crate::router::{Api, Caller};
use crate::scopes::ApiScope;

/// `POST /coordination/requests`: a new request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRequest {
    /// The project scope the request is in. Its owner may be somebody else.
    pub scope: ScopeRef,
    /// The occurrence, of the kind `request-created`.
    pub event: CoordinationEvent,
    /// What is asked for.
    pub content: RequestContent,
}

/// `POST /coordination/requests/{id}/transitions`: a step of a request. The kind
/// of the event says which.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepRequest {
    /// The project scope the request is in.
    pub scope: ScopeRef,
    /// The occurrence, with the revision it is about and the version seen.
    pub event: CoordinationEvent,
    /// Which recipient acknowledges, declines or accepts, by its position.
    #[serde(default)]
    pub recipient: Option<usize>,
    /// What a resolver found.
    #[serde(default)]
    pub disposition: Option<Disposition>,
    /// What a revision asks for.
    #[serde(default)]
    pub content: Option<RequestContent>,
    /// What comes back with a report of work.
    #[serde(default)]
    pub handback: Option<Handback>,
}

/// What was recorded. It says nothing of work outside this store.
#[derive(Debug, Serialize)]
pub struct ReceiptOut {
    /// The place in the scope's order.
    pub seq: u64,
    /// The request and the revision that the step led to.
    pub request: RequestRef,
    /// The version it led to.
    pub version: u64,
    /// Where the work stood then.
    pub work: &'static str,
    /// When it was recorded.
    pub recorded: UnixSeconds,
    /// Whether this very submission was recorded before.
    pub repeated: bool,
    /// The requests it waits for that the scope does not know.
    pub unknown_dependencies: Vec<RequestRef>,
}

impl ReceiptOut {
    fn new(receipt: Receipt, repeated: bool, unknown: Vec<RequestRef>) -> Self {
        Self {
            seq: receipt.seq,
            request: receipt.request,
            version: receipt.version,
            work: receipt.work.label(),
            recorded: receipt.recorded,
            repeated,
            unknown_dependencies: unknown,
        }
    }
}

/// A refusal of the store, and what a client needs to go on.
#[derive(Debug)]
pub struct Refused {
    error: ApiError,
    members: Map<String, Value>,
}

#[derive(Serialize)]
struct Told {
    #[serde(flatten)]
    problem: Problem,
    #[serde(flatten)]
    members: Map<String, Value>,
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let told = Told {
            problem: self.error.problem(),
            members: self.members,
        };
        let status = self.error.status();
        let Ok(body) = serde_json::to_vec(&told) else {
            return self.error.into_response();
        };
        let mut response = (status, body).into_response();
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(PROBLEM_JSON));
        if status == StatusCode::SERVICE_UNAVAILABLE {
            headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

impl From<ApiError> for Refused {
    fn from(error: ApiError) -> Self {
        Self {
            error,
            members: Map::new(),
        }
    }
}

impl From<Error> for Refused {
    fn from(error: Error) -> Self {
        ApiError::from(error).into()
    }
}

impl Refused {
    pub(crate) fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        ApiError::new(status, code, detail).into()
    }

    pub(crate) fn with(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.members.insert(name.to_owned(), value.into());
        self
    }

    fn current(self, current: Expected) -> Self {
        let current = json!({ "revision": current.revision, "version": current.version });
        self.with("current", current)
    }
}

impl From<Denial> for Refused {
    /// One answer for a scope, a grant and a request that are not there, so that
    /// none of them is told from another.
    fn from(denial: Denial) -> Self {
        let conflict = |code, detail: &str| Self::new(StatusCode::CONFLICT, code, detail);
        let wrong = |code, detail: &str| Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, detail);
        match denial {
            Denial::NoGrant | Denial::UnknownRequest => ApiError::not_found().into(),
            Denial::Rule(refusal) => refusal.into(),
            Denial::IdentityConflict => conflict(
                "identity_conflict",
                "this source and id were used for another submission",
            ),
            Denial::Erased => Self::new(
                StatusCode::GONE,
                "erased",
                "what this request says was erased",
            ),
            Denial::RequestExists => {
                conflict("request_exists", "the scope has a request of that id")
            }
            Denial::NoSuchRecipient { recipient } => {
                wrong("no_such_recipient", "nobody has a grant as this recipient")
                    .with("recipient", recipient)
            }
            Denial::Contradiction { field } => {
                wrong("contradiction", "a field disagrees with the rest").with("field", field)
            }
            Denial::Withheld { detector } => {
                wrong("withheld", "the write gate holds a text back").with("detector", detector)
            }
            Denial::Limit { what, most } => wrong("limit_reached", "over a limit")
                .with("limit", what)
                .with("most", most),
            Denial::OtherFindings => conflict(
                "other_findings",
                "other findings stand about this by now; look again",
            ),
            Denial::NotServed => {
                conflict("not_served", "this is beyond what the consumer was served")
            }
            Denial::NotFetched(request) => conflict(
                "not_fetched",
                "a revision before this is for the consumer and was not fetched",
            )
            .with(
                "request",
                json!({ "id": request.id.as_str(), "revision": request.revision }),
            ),
            Denial::Busy => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "the scope is being written to; send the same bytes again",
            ),
        }
    }
}

impl From<Refusal> for Refused {
    fn from(refusal: Refusal) -> Self {
        let conflict = |code, detail: &str| Self::new(StatusCode::CONFLICT, code, detail);
        let wrong = |code, detail: &str| Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, detail);
        match refusal {
            Refusal::NotPermitted { needs } => Self::new(
                StatusCode::FORBIDDEN,
                "not_permitted",
                format!("this needs {needs}"),
            ),
            Refusal::NeedsPerson => Self::new(
                StatusCode::FORBIDDEN,
                "interactive_principal_required",
                "a person has to do this",
            ),
            Refusal::OtherRevision { current } => {
                conflict("other_revision", "this is not the current revision").current(current)
            }
            Refusal::StaleVersion { current } => {
                conflict("stale_version", "somebody was first").current(current)
            }
            Refusal::AlreadyAccepted { by, current } => {
                conflict("already_accepted", "a recipient has the work already")
                    .with("recipient", by.recipient)
                    .current(current)
            }
            Refusal::Closed { state } => conflict(
                "request_closed",
                "the request is closed; taking it up again is a new request",
            )
            .with("work", state.label()),
            Refusal::Delivery { state } => conflict(
                "delivery_state",
                "the recipient's delivery is not where this starts from",
            )
            .with("delivery", state.label()),
            Refusal::Disposition { criterion } => wrong(
                "disposition",
                "a criterion is not disposed of exactly once, or is not one of the request",
            )
            .with("criterion", criterion.as_str()),
            Refusal::Reason { criterion } => {
                wrong("reason_missing", "an exception gives no reason")
                    .with("criterion", criterion.as_str())
            }
            Refusal::Fixed { field } => {
                wrong("fixed", "a revision cannot change this field like this").with("field", field)
            }
            Refusal::Cycle { path } => {
                let path: Vec<&str> = path.iter().map(RequestId::as_str).collect();
                wrong("cycle", "the dependencies lead back to the request").with("path", path)
            }
            Refusal::Exhausted => conflict("exhausted", "the request has no next version"),
        }
    }
}

/// Who asks, as the chassis authenticated it. This is the one place that says who
/// decides in person (D-34).
#[must_use]
pub fn sender(caller: &Caller) -> Sender {
    Sender {
        subject: caller.sub().clone(),
        client: caller.client_id().map(str::to_owned),
        presence: if caller.is_service() {
            Presence::Program
        } else if caller.holds(ApiScope::CoordinationAdmin) {
            Presence::Person
        } else {
            Presence::SignedIn
        },
    }
}

/// The project scope that `named` is. Unlike every other route, this lets a caller
/// name a scope of somebody else, because the scope's grants decide here (D-11).
pub(crate) fn scope_of(named: ScopeRef, caller: &Sub) -> ApiResult<Scope> {
    let ScopeRef {
        kind,
        project,
        share,
        owner,
    } = named;
    match (kind.as_str(), project, share) {
        ("project", Some(key), None) => {
            let owner = owner.map_or_else(|| caller.clone(), Sub::new);
            let key = ProjectKey::new(key)
                .map_err(|_| ApiError::invalid("scope.project is not a project key"))?;
            Ok(Scope::project(owner, key))
        }
        _ => Err(ApiError::invalid(
            "coordination is in a project scope, named by its project",
        )),
    }
}

/// Read a body. What cannot be read is named by its field or its place, never by
/// what was sent.
pub(crate) fn body<T: DeserializeOwned>(bytes: &Bytes) -> ApiResult<T> {
    let error = match serde_json::from_slice(bytes) {
        Ok(read) => return Ok(read),
        Err(error) => error,
    };
    if let Ok(sent) = serde_json::from_slice::<Value>(bytes) {
        let text = |at: &str| sent.pointer(at).and_then(Value::as_str);
        for (at, only) in [
            ("/event/specversion", COORDINATION_SPEC_VERSION),
            ("/event/dataschema", COORDINATION_SCHEMA),
        ] {
            if text(at).is_some_and(|sent| sent != only) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "unsupported_version",
                    format!(
                        "this cell reads specversion {COORDINATION_SPEC_VERSION} and dataschema {COORDINATION_SCHEMA}"
                    ),
                ));
            }
        }
        if text("/event/data/kind").is_some_and(|kind| kind.parse::<CoordinationKind>().is_err()) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "unknown_kind",
                "the event's kind is not one of version 1",
            ));
        }
    }
    let (code, what) = if is_unknown_field(&error) {
        ("unknown_field", "a field is not one of version 1")
    } else {
        ("invalid_request", "the request is malformed")
    };
    let place = format!(
        "{what}, at line {}, column {}",
        error.line(),
        error.column()
    );
    Err(ApiError::new(StatusCode::BAD_REQUEST, code, place))
}

/// Whether `error` is about a field that the type does not have. serde has no kind
/// for that, so its words are compared with those it uses for such an error now.
fn is_unknown_field(error: &serde_json::Error) -> bool {
    const NAME: &str = "\u{0}";
    let probe = <serde_json::Error as serde::de::Error>::unknown_field(NAME, &[]).to_string();
    probe
        .split_once(NAME)
        .is_some_and(|(before, _)| !before.is_empty() && error.to_string().starts_with(before))
}

/// Whether `id` is a UUID in its one written form: lower case, with hyphens.
#[must_use]
pub fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(at, byte)| {
            if matches!(at, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                matches!(byte, b'0'..=b'9' | b'a'..=b'f')
            }
        })
}

/// Refuse a request id that is not a UUID, wherever a submission names one.
pub(crate) fn uuids(event: &CoordinationEvent, content: Option<&RequestContent>) -> ApiResult<()> {
    let content = content.map(RequestContent::parts);
    let waits_for = content.into_iter().flat_map(|parts| &parts.dependencies);
    let follows = content.and_then(|parts| parts.follows.as_ref());
    let named = event.payload().parts().request.iter();
    if named
        .chain(waits_for)
        .chain(follows)
        .all(|request| is_uuid(request.id.as_str()))
    {
        return Ok(());
    }
    Err(ApiError::request_id())
}

/// Refuse a handback with an event that reports no work. It is read from the bytes of the
/// event later, so the store has nothing else to do with it.
pub(crate) fn comes_with(
    event: &CoordinationEvent,
    handback: Option<&Handback>,
) -> Result<(), Denial> {
    handback
        .map_or(Ok(()), |one| one.check_in(event.payload()))
        .map_err(|_| Denial::Contradiction { field: "handback" })
}

/// What a step asks for: the event's kind says which, and only what that kind
/// needs may come with it.
fn asked(kind: CoordinationKind, step: StepRequest) -> ApiResult<Asked> {
    use CoordinationKind as Kind;
    let action = match (kind, step.recipient, step.disposition, step.content) {
        (Kind::DeliveryAcknowledged, Some(recipient), None, None) => {
            Action::Acknowledge { recipient }
        }
        (Kind::DeliveryDeclined, Some(recipient), None, None) => Action::Decline { recipient },
        (Kind::WorkAccepted, Some(recipient), None, None) => Action::Accept { recipient },
        (Kind::WorkBlocked, None, None, None) => Action::Block,
        (Kind::WorkReported, None, None, None) => Action::Report,
        (Kind::RequestResolved, None, Some(found), None) => Action::Resolve(found),
        (Kind::RequestCancelled, None, None, None) => Action::Cancel,
        (Kind::ExecutorStopped, None, None, None) => Action::Stopped,
        (Kind::RequestRevised, None, None, Some(content)) => Action::Revise(Box::new(content)),
        (
            Kind::RequestCreated
            | Kind::SourceObserved
            | Kind::ObservationCorrected
            | Kind::ContentErased,
            ..,
        ) => {
            return Err(ApiError::invalid("an event of this kind is not a step"));
        }
        _ => {
            return Err(ApiError::invalid(
                "acknowledging, declining and accepting name a recipient, resolving brings a \
                 disposition and revising a content; no other step has any of them",
            ));
        }
    };
    Ok(Asked::Act(action))
}

async fn submit(
    api: &Api,
    caller: &Caller,
    scope: &Scope,
    submission: Submission<'_>,
) -> Result<Response, Refused> {
    let created = matches!(submission.asked, Asked::Create(_));
    let by = sender(caller);
    let done = CoordinationRepo::submit(api.app.store(), scope, &by, submission, now()).await?;
    let (status, receipt) = match done {
        Submitted::Recorded(receipt, unknown) => {
            let status = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let unknown = unknown.into_iter().collect();
            (status, ReceiptOut::new(receipt, false, unknown))
        }
        Submitted::Repeated(receipt) => {
            (StatusCode::OK, ReceiptOut::new(receipt, true, Vec::new()))
        }
        Submitted::Refused(denial) => return Err(denial.into()),
    };
    Ok((status, Json(receipt)).into_response())
}

/// `POST /coordination/requests`: 201 with the receipt, or 200 for a repeat.
///
/// # Errors
///
/// 400 for a malformed body, 404 without a grant in the scope, and what the store
/// refuses, each with a code of its own.
pub async fn create(
    State(api): State<Api>,
    caller: Caller,
    bytes: Bytes,
) -> Result<Response, Refused> {
    let sent: CreateRequest = body(&bytes)?;
    let scope = scope_of(sent.scope, caller.sub())?;
    uuids(&sent.event, Some(&sent.content))?;
    let submission = Submission {
        event: &sent.event,
        asked: &Asked::Create(Box::new(sent.content)),
        original: &bytes,
    };
    submit(&api, &caller, &scope, submission).await
}

/// `POST /coordination/requests/{id}/transitions`: 200 with the receipt.
///
/// # Errors
///
/// As [`create`]; 409 with what is current when somebody was first.
pub async fn step(
    State(api): State<Api>,
    caller: Caller,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Response, Refused> {
    let sent: StepRequest = body(&bytes)?;
    uuids(&sent.event, sent.content.as_ref())?;
    comes_with(&sent.event, sent.handback.as_ref())?;
    let scope = scope_of(sent.scope.clone(), caller.sub())?;
    let parts = sent.event.payload().parts();
    if parts
        .request
        .as_ref()
        .is_none_or(|one| one.id.as_str() != id)
    {
        return Err(Denial::Contradiction {
            field: "request.id",
        }
        .into());
    }
    let event = sent.event.clone();
    let asked = asked(event.payload().parts().kind, sent)?;
    let submission = Submission {
        event: &event,
        asked: &asked,
        original: &bytes,
    };
    submit(&api, &caller, &scope, submission).await
}

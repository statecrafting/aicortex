//! The provider-neutral session push contract (033 B-1, B-3, B-4, B-5).

use aicortex_api::dto::ScopeRef;
use aicortex_api::{ApiError, ApiResult};
use aicortex_types::{
    Actor, ActorId, AgentOrigin, Importance, MemoryBody, MemoryId, MemoryKind, MemoryParts,
    ProjectKey, Provenance, Scope, SourceRef, SourceSystem, TrustClass,
};
use axum::http::{StatusCode, Uri};
use rahi_types::{Sub, UnixSeconds};
use serde::{Deserialize, Serialize};

/// Maximum events in one request (033 B-1).
pub const MAX_EVENTS: usize = 100;
/// Maximum request bytes, checked before JSON parsing (033 B-1).
pub const MAX_REQUEST_BYTES: usize = 256 * 1024;
/// Maximum links in an event (033 B-1).
pub const MAX_LINKS: usize = 16;
/// The published versioned contract (033 B-1).
pub const SCHEMA: &str = include_str!("../schema/session-event.schema.json");

/// An open producer identity, independent of the adapter registry (033 B-1).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Producer {
    /// Producer name (033 B-1).
    pub id: SourceSystem,
    /// Producer version (033 B-1).
    pub version: String,
}

/// The closed event vocabulary (033 B-1).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A sealed choice (033 B-4).
    Decision,
    /// A revision of an earlier claim (033 B-4).
    Correction,
    /// What happened (033 B-4).
    Outcome,
    /// Work that is blocked (033 B-4).
    Blocker,
}

impl EventKind {
    /// Map onto existing kinds without extending the memory vocabulary (033 B-4).
    #[must_use]
    pub const fn memory_kind(self) -> MemoryKind {
        match self {
            Self::Decision => MemoryKind::Decision,
            Self::Correction => MemoryKind::Correction,
            // An outcome reports what happened; a blocker identifies work to do.
            Self::Outcome => MemoryKind::Observation,
            Self::Blocker => MemoryKind::Task,
        }
    }
}

/// The asserted speaker, never a promotion authority (033 B-3, B-7).
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    /// A person named by the producer (033 B-3).
    Human,
    /// An agent named by the producer (033 B-3).
    Agent,
}

/// Who the producer says made the assertion (033 B-3).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionActor {
    /// Speaker category (033 B-3).
    pub kind: ActorKind,
    /// Speaker identifier (033 B-1).
    pub id: ActorId,
    /// Model identifier, when known (033 B-1).
    pub model: Option<String>,
}

/// One session event, with no implicit trust or promotion fields (033 B-1).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionEvent {
    /// The originating runtime (033 B-1).
    pub producer: Producer,
    /// Unique within the producer (033 B-6).
    pub event_id: String,
    /// Originating session (033 B-1).
    pub session_id: String,
    /// Originating project, also the default scope key (033 B-5).
    pub project: ProjectKey,
    /// Optional spec reference (033 B-4).
    pub spec: Option<String>,
    /// Optional task reference (033 B-4).
    pub task: Option<String>,
    /// The event taxonomy (033 B-1).
    pub kind: EventKind,
    /// The asserted speaker (033 B-3).
    pub actor: SessionActor,
    /// Time of the event, in Unix seconds (033 B-1).
    pub timestamp: u64,
    /// Untrusted assertion text (033 B-7).
    pub body: String,
    /// Optional HTTP(S) source links, never fetched (033 B-1).
    pub links: Option<Vec<String>>,
    /// Memory corrected, if identified (033 B-4).
    pub corrects: Option<MemoryId>,
    /// Explicit destination, subject to the existing scope predicate (033 B-5).
    pub scope: Option<ScopeRef>,
}

fn invalid() -> ApiError {
    // Serde and type errors can quote attacker-controlled text. Never echo them.
    ApiError::invalid("the session event does not satisfy the published contract")
}

/// Lengths count characters, as JSON Schema's `maxLength` does (033 D-4);
/// the request's byte ceiling bounds the whole body.
fn key(text: &str) -> bool {
    !text.is_empty()
        && text.chars().count() <= 512
        && text.trim() == text
        && !text.chars().any(char::is_control)
}

impl SessionEvent {
    /// Validate bounds and field combinations before any write (033 B-1).
    ///
    /// # Errors
    /// A content-free problem when the event violates the contract.
    pub fn validate(&self) -> ApiResult<()> {
        let required = [&self.producer.version, &self.event_id, &self.session_id];
        let owner = self.scope.as_ref().and_then(|scope| scope.owner.clone());
        let optional = [&self.spec, &self.task, &self.actor.model, &owner];
        if required.iter().any(|text| !key(text))
            || optional
                .iter()
                .filter_map(|text| text.as_ref())
                .any(|text| !key(text))
            || self.timestamp > 253_402_300_799
            || self.body.is_empty()
            || self.body.chars().count() > 65_536
            || (self.corrects.is_some() && self.kind != EventKind::Correction)
        {
            return Err(invalid());
        }
        if let Some(links) = &self.links
            && (links.len() > MAX_LINKS || links.iter().any(|link| !valid_link(link)))
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// Resolve the destination before probing any idempotency key (033 B-5).
    ///
    /// # Errors
    /// A missing resource for an unreachable scope, or a malformed contract.
    pub fn destination(&self, caller: &Sub) -> ApiResult<Scope> {
        match &self.scope {
            Some(scope) => scope.resolve(caller).map_err(|error| {
                if error.status() == StatusCode::NOT_FOUND {
                    ApiError::not_found()
                } else {
                    invalid()
                }
            }),
            None => Ok(Scope::project(caller.clone(), self.project.clone())),
        }
    }

    /// Build an assertion with complete source context (033 B-3, B-4).
    ///
    /// # Errors
    /// A content-free problem for invalid input or timestamps.
    pub fn memory_parts(&self, scope: Scope, now: UnixSeconds) -> ApiResult<MemoryParts> {
        self.validate()?;
        let actor = match self.actor.kind {
            ActorKind::Human => Actor::human(self.actor.id.clone()),
            ActorKind::Agent => Actor::agent(
                self.actor.id.clone(),
                AgentOrigin {
                    client: Some(self.producer.id.to_string()),
                    model: self.actor.model.clone(),
                },
            ),
        };
        // No entity-hint API exists on capture. Preserve the project and spec
        // as source context for the ordinary downstream extraction path (033 B-4).
        let context = serde_json::json!({
            "producer": self.producer, "session_id": self.session_id,
            "project": self.project, "spec": self.spec, "task": self.task,
            "links": self.links, "corrects": self.corrects,
        });
        let source = SourceRef::new(self.producer.id.clone())
            .with_external_id(&self.event_id)
            .with_locator(context.to_string());
        Ok(MemoryParts {
            id: MemoryId::now_v7(),
            scope,
            kind: self.kind.memory_kind(),
            body: MemoryBody::text(self.body.clone()),
            actor,
            provenance: Provenance::captured(source, UnixSeconds::new(self.timestamp), now),
            trust: TrustClass::Assertion,
            importance: Importance::at(now).map_err(|_| invalid())?,
            created: now,
        })
    }
}

fn valid_link(link: &str) -> bool {
    if link.chars().count() > 2048 || link.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    link.parse::<Uri>().ok().is_some_and(|uri| {
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.host().is_some_and(|host| !host.is_empty())
            && uri
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@'))
    })
}

/// Parse one event or a bounded array; validate the entire request first (033 B-1).
///
/// # Errors
/// A named, content-free problem; unknown kinds use `unknown_event_kind`.
pub fn parse(bytes: &[u8]) -> ApiResult<Vec<SessionEvent>> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "session requests are at most 256 KiB",
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let values = match value {
        serde_json::Value::Array(values) => values,
        value => vec![value],
    };
    if values.is_empty() || values.len() > MAX_EVENTS {
        return Err(invalid());
    }
    values
        .into_iter()
        .map(|value| {
            if let Some(kind) = value.get("kind").and_then(serde_json::Value::as_str)
                && !matches!(kind, "decision" | "correction" | "outcome" | "blocker")
            {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "unknown_event_kind",
                    "the event kind is not supported",
                ));
            }
            let event: SessionEvent = serde_json::from_value(value).map_err(|_| invalid())?;
            event.validate()?;
            Ok(event)
        })
        .collect()
}

//! What one coordination occurrence says (spec 045 B-1, B-2, B-6).
//!
//! A [`CoordinationEvent`] is a CloudEvents 1.0 envelope around a closed
//! [`CoordinationPayload`]. Both exist only in a legal shape, whether built or
//! read. Everything in them is a claim by whoever sent them: a scope, an actor
//! or a role named here grants nothing, and the store checks each against the
//! authenticated request.
//!
//! Extension attributes are kept apart from the payload, so nothing that
//! decides authority can read one by mistake.

use std::collections::BTreeMap;

use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use rahi_types::UnixSeconds;

use crate::actor::ActorId;
use crate::claim_time::{checked_string, closed_vocabulary};
use crate::coordination_evidence::{EvidenceRef, checked_text, checked_uri};
use crate::error::{Result, TypeError, validate_key};

/// The CloudEvents version of the envelope.
pub const COORDINATION_SPEC_VERSION: &str = "1.0";
/// The identifier of the payload's schema. It names a version, not an address.
pub const COORDINATION_SCHEMA: &str = "urn:aicortex:coordination:1";
/// The media type of the payload.
const CONTENT_TYPE: &str = "application/json";
/// Most recipients, superseded occurrences or extension attributes of one event.
pub(crate) const MAX_ITEMS: usize = 64;
/// Most evidence references of one event.
const MAX_EVIDENCE: usize = 256;

closed_vocabulary! {
    /// What kind of occurrence an event records.
    CoordinationKind, "kind", COORDINATION_KINDS {
        /// A request was created.
        RequestCreated => "request-created",
        /// A request has a new revision.
        RequestRevised => "request-revised",
        /// A recipient has a revision. No work has started.
        DeliveryAcknowledged => "delivery-acknowledged",
        /// A recipient will not take a revision.
        DeliveryDeclined => "delivery-declined",
        /// A recipient took the work on.
        WorkAccepted => "work-accepted",
        /// The work cannot go on.
        WorkBlocked => "work-blocked",
        /// A recipient claims completion.
        WorkReported => "work-reported",
        /// A resolver closed the request.
        RequestResolved => "request-resolved",
        /// The request was cancelled. Execution may not have stopped.
        RequestCancelled => "request-cancelled",
        /// An executor says that it stopped.
        ExecutorStopped => "executor-stopped",
        /// Evidence was seen at a source.
        SourceObserved => "source-observed",
        /// An earlier observation is corrected.
        ObservationCorrected => "observation-corrected",
        /// Content was erased.
        ContentErased => "content-erased",
    }
}

impl CoordinationKind {
    /// The envelope's `type` for this kind.
    #[must_use]
    pub fn event_type(self) -> String {
        format!("aicortex.coordination.{self}.v1")
    }

    /// Whether an event of this kind is about one revision of a request.
    #[must_use]
    pub const fn names_request(self) -> bool {
        !matches!(
            self,
            Self::SourceObserved | Self::ObservationCorrected | Self::ContentErased
        )
    }
}

closed_vocabulary! {
    /// Where the work of a request stands (B-3).
    WorkState, "workState", WORK_STATES {
        /// Nobody has taken it.
        Open => "open",
        /// A recipient took it.
        Accepted => "accepted",
        /// It cannot go on.
        Blocked => "blocked",
        /// A recipient claims completion. That is not `resolved`.
        Reported => "reported",
        /// A resolver closed it.
        Resolved => "resolved",
        /// It was cancelled.
        Cancelled => "cancelled",
        /// A later revision replaced it.
        Superseded => "superseded",
    }
}

impl WorkState {
    /// Whether nothing follows it. Reopening makes a new request (B-3).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Resolved | Self::Cancelled | Self::Superseded)
    }
}

closed_vocabulary! {
    /// Where a revision stands with one recipient (B-3).
    DeliveryState, "deliveryState", DELIVERY_STATES {
        /// It has not reached the recipient.
        Pending => "pending",
        /// It reached the recipient.
        Delivered => "delivered",
        /// The recipient said so. No work has started.
        Acknowledged => "acknowledged",
        /// The recipient will not take it.
        Declined => "declined",
    }
}

closed_vocabulary! {
    /// What a principal is granted in a coordination scope (B-3).
    CoordinationRole, "role", COORDINATION_ROLES {
        /// Creates, revises and cancels.
        Owner => "owner",
        /// Receives and works.
        Recipient => "recipient",
        /// Resolves.
        Resolver => "resolver",
    }
}

checked_string! {
    /// The scope an event claims to belong to. The server compares it with the
    /// scope of the authenticated request.
    CoordinationScope, "scope", validate_key
}
checked_string! {
    /// A conversation or case: what several requests belong to.
    CaseId, "conversation", validate_key
}
checked_string! {
    /// A request, across its revisions.
    RequestId, "request.id", validate_key
}
checked_string! {
    /// One run or session of a producer. It tells two processes of one client
    /// apart and gives neither a permission.
    RunId, "run", validate_key
}
checked_string! {
    /// What ties occurrences together that belong to one piece of work.
    CorrelationId, "correlation", validate_key
}
checked_string! {
    /// A body held as an object of its own, so that it can be erased.
    BodyRef, "body", validate_key
}
checked_string! {
    /// An event's id, unique for its source.
    EventId, "id", validate_key
}
checked_string! {
    /// Where an event comes from: a URI reference without credentials.
    EventSource, "source", checked_uri
}

/// One revision of a request.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestRef {
    /// The request.
    pub id: RequestId,
    /// The revision, from 1.
    pub revision: core::num::NonZeroU32,
}

/// Another occurrence, by its identity.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventRef {
    /// Its source.
    pub source: EventSource,
    /// Its id there.
    pub id: EventId,
}

/// The software that made an event. Attribution, not an identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Producer {
    name: String,
    version: String,
}

impl Producer {
    /// A producer by name and version.
    ///
    /// # Errors
    ///
    /// [`TypeError::Invalid`] naming the field that is not a key.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Result<Self> {
        let (name, version) = (name.into(), version.into());
        validate_key("producer.name", &name)?;
        validate_key("producer.version", &version)?;
        Ok(Self { name, version })
    }

    /// Its name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its version.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }
}

impl<'de> Deserialize<'de> for Producer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            name: String,
            version: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        Self::new(raw.name, raw.version).map_err(D::Error::custom)
    }
}

/// Whom an event is for. Naming a repository or a role grants nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipientRef {
    /// A scope, when it is not the event's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<CoordinationScope>,
    /// A repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// A role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<CoordinationRole>,
}

/// The fields of a payload, before they are checked together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CoordinationParts {
    /// What happened.
    pub kind: CoordinationKind,
    /// The scope the sender claims.
    pub scope: CoordinationScope,
    /// The conversation or case.
    pub conversation: CaseId,
    /// The revision it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestRef>,
    /// The software that made it.
    pub producer: Producer,
    /// The actor the sender claims.
    pub actor: ActorId,
    /// The run or session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunId>,
    /// Whom it is for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recipients: Vec<RecipientRef>,
    /// What it belongs with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<CorrelationId>,
    /// The occurrence that caused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation: Option<EventRef>,
    /// The version of the request that the sender saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    /// Occurrences that this one replaces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<EventRef>,
    /// What it rests on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<EvidenceRef>,
    /// Its text, held elsewhere. The text is never read as a grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<BodyRef>,
    /// When the sender saw it. The server's own time of record is not here.
    pub observed_at: UnixSeconds,
    /// When it happened, if the source says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_at: Option<UnixSeconds>,
}

/// A payload whose fields agree with each other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct CoordinationPayload(CoordinationParts);

impl CoordinationPayload {
    /// Check `parts` together.
    ///
    /// # Errors
    ///
    /// [`TypeError::MissingField`] when the kind needs a request, evidence or a
    /// replaced occurrence and has none; [`TypeError::Invalid`] for a recipient
    /// that names nobody, evidence with a field out of shape, or a list that is
    /// too long.
    pub fn new(parts: CoordinationParts) -> Result<Self> {
        let kind = parts.kind;
        let needs = |field, context, missing: bool| {
            if missing {
                Err(TypeError::MissingField { field, context })
            } else {
                Ok(())
            }
        };
        needs(
            "request",
            "an event about a request",
            kind.names_request() && parts.request.is_none(),
        )?;
        needs(
            "evidence",
            "an observation",
            kind == CoordinationKind::SourceObserved && parts.evidence.is_empty(),
        )?;
        needs(
            "supersedes",
            "a correction",
            kind == CoordinationKind::ObservationCorrected && parts.supersedes.is_empty(),
        )?;
        at_most("recipients", parts.recipients.len(), MAX_ITEMS)?;
        at_most("supersedes", parts.supersedes.len(), MAX_ITEMS)?;
        at_most("evidence", parts.evidence.len(), MAX_EVIDENCE)?;
        for evidence in &parts.evidence {
            evidence.check()?;
        }
        checked_recipients(&parts.recipients)?;
        Ok(Self(parts))
    }

    /// The fields.
    #[must_use]
    pub const fn parts(&self) -> &CoordinationParts {
        &self.0
    }
}

impl<'de> Deserialize<'de> for CoordinationPayload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        Self::new(CoordinationParts::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

/// Refuse a recipient that names nobody.
pub(crate) fn checked_recipients(recipients: &[RecipientRef]) -> Result<()> {
    for recipient in recipients {
        if let Some(repository) = &recipient.repository {
            checked_text("recipients.repository", repository)?;
        } else if recipient.scope.is_none() && recipient.role.is_none() {
            return Err(TypeError::Invalid {
                field: "recipients",
                reason: "names nobody".to_owned(),
            });
        }
    }
    Ok(())
}

pub(crate) fn at_most(field: &'static str, count: usize, most: usize) -> Result<()> {
    if count > most {
        return Err(TypeError::Invalid {
            field,
            reason: format!("has {count} entries, over the {most} ceiling"),
        });
    }
    Ok(())
}

/// The value of an extension attribute: a CloudEvents boolean, integer or string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ExtensionValue {
    /// A boolean.
    Boolean(bool),
    /// An integer of 32 bits, which is all CloudEvents has.
    Integer(i32),
    /// Text.
    Text(String),
}

/// Extension attributes by name. Kept for the record, and read by nothing that
/// decides anything.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Extensions(BTreeMap<String, ExtensionValue>);

impl Extensions {
    /// Add one attribute.
    ///
    /// # Errors
    ///
    /// [`TypeError::Invalid`] naming `extension` for a name that is not
    /// lowercase letters and digits, one that is there already, text that is too
    /// long, or one attribute too many.
    pub fn insert(&mut self, name: impl Into<String>, value: ExtensionValue) -> Result<()> {
        let name = name.into();
        let refused = |reason: String| {
            Err(TypeError::Invalid {
                field: "extension",
                reason,
            })
        };
        let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        if name.is_empty() || name.len() > 64 || !name.bytes().all(plain) {
            return refused(format!("{name:?} is not a name of an extension attribute"));
        }
        if RESERVED.contains(&name.as_str()) || self.0.contains_key(&name) {
            return refused(format!("{name:?} is there already"));
        }
        if let ExtensionValue::Text(text) = &value {
            checked_text("extension", text)?;
        }
        at_most("extension", self.0.len().saturating_add(1), MAX_ITEMS)?;
        self.0.insert(name, value);
        Ok(())
    }

    /// The attributes, in the order of their names.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ExtensionValue)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }
}

/// The envelope's own attributes, which no extension may be named after.
const RESERVED: &[&str] = &[
    "specversion",
    "id",
    "source",
    "type",
    "dataschema",
    "datacontenttype",
    "subject",
    "time",
    "data",
];

impl<'de> Deserialize<'de> for Extensions {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        struct Attributes;

        impl<'de> Visitor<'de> for Attributes {
            type Value = Extensions;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("extension attributes")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> core::result::Result<Extensions, A::Error> {
                let mut read = Extensions::default();
                while let Some(name) = map.next_key::<String>()? {
                    let value = map.next_value().map_err(|_| {
                        A::Error::custom(format!(
                            "extension: {name:?} is not a boolean, a 32-bit integer or a string"
                        ))
                    })?;
                    read.insert(name, value).map_err(A::Error::custom)?;
                }
                Ok(read)
            }
        }

        deserializer.deserialize_map(Attributes)
    }
}

/// One occurrence in its envelope.
///
/// Its identity is its source and id, within a scope and the authenticated
/// binding of that source. The bytes it arrived in are what a duplicate is
/// compared with, not this value, which another writer could spell differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoordinationEvent {
    id: EventId,
    source: EventSource,
    subject: Option<String>,
    time: Option<String>,
    payload: CoordinationPayload,
    extensions: Extensions,
}

impl CoordinationEvent {
    /// An event without optional attributes.
    #[must_use]
    pub fn new(source: EventSource, id: EventId, payload: CoordinationPayload) -> Self {
        Self {
            id,
            source,
            subject: None,
            time: None,
            payload,
            extensions: Extensions::default(),
        }
    }

    /// The same event with these extension attributes.
    #[must_use]
    pub fn with_extensions(mut self, extensions: Extensions) -> Self {
        self.extensions = extensions;
        self
    }

    /// Its identity at its source.
    #[must_use]
    pub fn identity(&self) -> EventRef {
        EventRef {
            source: self.source.clone(),
            id: self.id.clone(),
        }
    }

    /// The payload.
    #[must_use]
    pub const fn payload(&self) -> &CoordinationPayload {
        &self.payload
    }

    /// CloudEvents' `subject`, as sent. Recipients are in the payload.
    #[must_use]
    pub fn subject(&self) -> Option<&str> {
        self.subject.as_deref()
    }

    /// CloudEvents' `time`, as sent. It is not read: the payload has the times
    /// that count.
    #[must_use]
    pub fn time(&self) -> Option<&str> {
        self.time.as_deref()
    }

    /// The extension attributes.
    #[must_use]
    pub const fn extensions(&self) -> &Extensions {
        &self.extensions
    }
}

/// The envelope as it is written.
#[derive(Serialize, Deserialize)]
struct Envelope {
    specversion: String,
    id: EventId,
    source: EventSource,
    #[serde(rename = "type")]
    event_type: String,
    dataschema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    datacontenttype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time: Option<String>,
    data: CoordinationPayload,
    #[serde(flatten)]
    extensions: Extensions,
}

impl Serialize for CoordinationEvent {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> core::result::Result<S::Ok, S::Error> {
        Envelope {
            specversion: COORDINATION_SPEC_VERSION.to_owned(),
            id: self.id.clone(),
            source: self.source.clone(),
            event_type: self.payload.parts().kind.event_type(),
            dataschema: COORDINATION_SCHEMA.to_owned(),
            datacontenttype: Some(CONTENT_TYPE.to_owned()),
            subject: self.subject.clone(),
            time: self.time.clone(),
            data: self.payload.clone(),
            extensions: self.extensions.clone(),
        }
        .serialize(serializer)
    }
}

impl TryFrom<Envelope> for CoordinationEvent {
    type Error = TypeError;

    fn try_from(read: Envelope) -> Result<Self> {
        let must = |field, value: &str, expected: &str| {
            if value == expected {
                Ok(())
            } else {
                Err(TypeError::Invalid {
                    field,
                    reason: format!("{value:?} is not {expected:?}"),
                })
            }
        };
        must("specversion", &read.specversion, COORDINATION_SPEC_VERSION)?;
        must("dataschema", &read.dataschema, COORDINATION_SCHEMA)?;
        let kind = read.data.parts().kind;
        must("type", &read.event_type, &kind.event_type())?;
        if let Some(media) = &read.datacontenttype {
            must("datacontenttype", media, CONTENT_TYPE)?;
        }
        for (field, text) in [("subject", &read.subject), ("time", &read.time)] {
            if let Some(text) = text {
                checked_text(field, text)?;
            }
        }
        Ok(Self {
            id: read.id,
            source: read.source,
            subject: read.subject,
            time: read.time,
            payload: read.data,
            extensions: read.extensions,
        })
    }
}

impl<'de> Deserialize<'de> for CoordinationEvent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        Envelope::deserialize(deserializer)?
            .try_into()
            .map_err(D::Error::custom)
    }
}

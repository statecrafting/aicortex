//! `/coordination/packets`: what one revision of a request asks of one recipient, to be read away from
//! this store (spec 045 B-9, D-47).
//!
//! It is a view of the records and never a source. The fields are what others may build
//! on; the Markdown is the same for people, and its layout is no contract. What a
//! participant wrote is normalized and stays inside the envelope of 019 in both.

use std::fmt::Write as _;

use aicortex_recall::{
    CoordinationEnvelope, FRAMING_STATEMENT, FRAMING_VERSION, frame_coordination,
    frame_coordination_lines,
};
use aicortex_store::{CoordinationReader, Denial, Fetched, Moved, Position, RequestView, ScopeId};
use aicortex_types::{
    CoordinationRole, DeliveryState, EvidenceRef, RequestContent, RequestRef, WorkState,
};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Response;
use rahi_types::{Error, Sub, UnixSeconds};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::capture::now;
use crate::coordination::{Refused, is_uuid, sender};
use crate::coordination_read::{found, named, normalized, query, unstored};
use crate::error::ApiError;
use crate::router::{Api, Caller};

/// The most requests whose text one answer has.
pub const MAX_PACKETS: usize = 20;

/// `GET /coordination/packets`: for which repository, and since when.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PacketsQuery {
    /// The project of the scope.
    pub project: String,
    /// Its owner; the caller when absent.
    #[serde(default)]
    pub owner: Option<String>,
    /// The name by which this reader confirms what it applied.
    pub consumer: String,
    /// The repository that the packets are for.
    pub repository: String,
    /// The position of the last dispatch. Without it, every open request has a packet.
    #[serde(default)]
    pub after: Option<String>,
    /// Only this request, whether it moved or not.
    #[serde(default)]
    pub request: Option<String>,
}

/// The packets of a dispatch, and what has none.
#[derive(Serialize)]
pub struct PacketsResponse {
    /// One for each recipient of each request that moved or that is not answered.
    pub packets: Vec<Packet>,
    /// The open requests that are answered and did not move.
    pub unchanged: Vec<RequestRef>,
    /// Those that should have a packet and have none, because the answer is full. Each
    /// is asked for by itself, before the position is used.
    pub omitted: Vec<RequestRef>,
    /// The place to give as `after` at the next dispatch.
    pub position: String,
}

/// `GET /coordination/packets`: what is asked of a repository, to be read elsewhere.
/// Handing a packet to a recipient delivers the request, as fetching it does (D-28).
///
/// # Errors
///
/// 400 for a malformed query, 404 without a grant in the scope, 409 for a position that
/// cannot be read on from.
pub async fn packets(
    State(api): State<Api>,
    caller: Caller,
    asked: Result<Query<PacketsQuery>, QueryRejection>,
) -> Result<Response, Refused> {
    let asked = query(asked)?;
    let after: Option<Position> = asked
        .after
        .map(|after| after.parse())
        .transpose()
        .map_err(|_| ApiError::invalid("after is no position"))?;
    if asked.request.as_ref().is_some_and(|id| !is_uuid(id)) {
        return Err(ApiError::request_id().into());
    }
    let scope = named(&caller, asked.project, asked.owner)?;
    let (store, by) = (api.app.store(), sender(&caller));
    // What moves after this and before the end is in the next dispatch too.
    let seen = found(CoordinationReader::snapshot(store, &scope, &by, &asked.consumer).await?)?;
    let moved = found(CoordinationReader::moved(store, &scope, &by, after.as_ref()).await?)?;
    let (id, position) = (ScopeId::of(&scope), seen.position);
    let issue = Issue {
        scope: &id,
        generated: now(),
        position: &position,
    };
    let mut told = PacketsResponse {
        packets: Vec::new(),
        unchanged: Vec::new(),
        omitted: Vec::new(),
        position: position.to_string(),
    };
    let mut full = 0;
    for view in seen.requests {
        let of = |one: &&Moved| one.request == view.request.id;
        let alone = asked.request.as_deref();
        let other = alone.is_some_and(|id| id != view.request.id.as_str());
        let mut mine = view.deliveries.iter();
        if other || !mine.any(|one| one.repository == asked.repository) {
            continue;
        }
        // One that is not there closed since.
        let Some(news) = moved.iter().find(of) else {
            continue;
        };
        let all = news.moved || alone.is_some();
        let wanted: Vec<_> = view
            .deliveries
            .iter()
            .filter(|one| one.repository == asked.repository && (all || unanswered(one.state)))
            .map(|one| one.recipient)
            .collect();
        if wanted.is_empty() {
            told.unchanged.push(view.request);
            continue;
        }
        if full == MAX_PACKETS {
            told.omitted.push(view.request);
            continue;
        }
        let read = CoordinationReader::fetch(store, &scope, &by, &view.request, now()).await?;
        let Fetched { view, content } = match read {
            // It was erased, and so cancelled, since.
            aicortex_store::Read::Refused(Denial::Erased) => continue,
            read => found(read)?,
        };
        if view.work.is_terminal() {
            continue;
        }
        full += 1;
        for recipient in wanted {
            let packet = Packet::render(issue, &view, &content, recipient, &news.unknown)?;
            told.packets.push(packet);
        }
    }
    Ok(unstored(Json(told)))
}

/// Whether a recipient has not said yet that it has the revision, or that it will not
/// take it.
const fn unanswered(state: DeliveryState) -> bool {
    matches!(state, DeliveryState::Pending | DeliveryState::Delivered)
}

/// What a packet says of itself: where and when it was made.
#[derive(Clone, Copy, Debug)]
pub struct Issue<'a> {
    /// The scope that the request is in.
    pub scope: &'a ScopeId,
    /// When it is made. Nothing else in a packet depends on the clock.
    pub generated: UnixSeconds,
    /// The place in the scope's order up to which it knows.
    pub position: &'a Position,
}

/// Whether anybody may act on a packet by itself. Nobody may.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Authorization {
    /// This store holds and issues none (B-1). A text that claims one is only a text.
    NoneHeldHere,
}

/// Something that this store cannot tell. It guesses nothing from a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum Unknown {
    /// The baseline names no commit and tree.
    BaselineCommit,
    /// The request waits for others, or its work is blocked, and the reader does not see
    /// that this is over.
    Blocked,
    /// No report has come yet that could bring this evidence.
    Evidence {
        /// Its position in what the request needs.
        at: usize,
    },
    /// Somebody looked and could not tell. The finding stands.
    Finding {
        /// The number of its report in the scope.
        report: u64,
    },
}

/// One revision of a request for one recipient.
#[derive(Serialize)]
pub struct Packet {
    /// The version of the framing sentence.
    pub framing_version: u32,
    /// The framing sentence, ahead of every envelope.
    pub framing: &'static str,
    /// Always true: nobody wrote this packet.
    pub is_generated: bool,
    /// When it was made.
    pub generated: UnixSeconds,
    /// The place up to which it knows.
    pub position: String,
    /// The scope as an event has to name it.
    pub scope: String,
    /// The exact revision, which an answer has to name.
    pub request: RequestRef,
    /// Its version.
    pub version: u64,
    /// Where the work stands.
    pub work: WorkState,
    /// Who wrote this revision.
    pub by: Sub,
    /// When this revision was recorded.
    pub created: UnixSeconds,
    /// By when it asks for the result.
    pub deadline: Option<UnixSeconds>,
    /// The recipient's position in the request.
    pub recipient: usize,
    /// Its role, when the request names one.
    pub role: Option<CoordinationRole>,
    /// Where the revision stands with it.
    pub delivery: DeliveryState,
    /// What the packet permits.
    pub authorization: Authorization,
    /// What this store cannot tell.
    pub unknown: Vec<Unknown>,
    /// What participants wrote, with the name of the repository.
    pub said: CoordinationEnvelope,
    /// The same for people.
    pub markdown: String,
}

impl Packet {
    /// Render the packet of `view` for its recipient at the position `recipient`.
    /// `reports` are those whose finding about the request stands and is `unknown`.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for a recipient that the view or the request does not have;
    /// [`Error::Integrity`] for a request that does not frame.
    pub fn render(
        issue: Issue<'_>,
        view: &RequestView,
        content: &RequestContent,
        recipient: usize,
        reports: &[u64],
    ) -> Result<Self, Error> {
        let parts = content.parts();
        let mut seen = view.deliveries.iter();
        let (Some(delivery), Some(named)) = (
            seen.find(|one| one.recipient == recipient),
            parts.recipients.get(recipient),
        ) else {
            return Err(Error::NotFound("the request has no such recipient".into()));
        };
        let broken = |error: serde_json::Error| {
            Error::Integrity(format!("a packet does not frame: {error}"))
        };
        let said = normalized(json!({
            "conversation": view.conversation.as_str(),
            "repository": delivery.repository,
            "content": serde_json::to_value(content).map_err(broken)?,
        }));
        let label = view.request.id.as_str();
        let mut packet = Self {
            framing_version: FRAMING_VERSION,
            framing: FRAMING_STATEMENT,
            is_generated: true,
            generated: issue.generated,
            position: issue.position.to_string(),
            scope: issue.scope.as_str().to_owned(),
            request: view.request.clone(),
            version: view.version,
            work: view.work,
            by: view.by.clone(),
            created: view.created,
            deadline: view.deadline,
            recipient,
            role: named.role,
            delivery: delivery.state,
            authorization: Authorization::NoneHeldHere,
            unknown: unknown(view, content, reports),
            said: frame_coordination(label, &said).map_err(broken)?,
            markdown: String::new(),
        };
        let readable = frame_coordination_lines(label, &said).map_err(broken)?;
        packet.markdown = packet.written(&readable);
        Ok(packet)
    }

    fn written(&self, said: &CoordinationEnvelope) -> String {
        let time = |at: UnixSeconds| format!("{} (Unix seconds)", at.get());
        let role = self.role.map_or("not named", CoordinationRole::label);
        let rows = [
            ("Request", code(self.request.id.as_str())),
            ("Revision", self.request.revision.to_string()),
            ("Version", self.version.to_string()),
            ("Scope", code(&self.scope)),
            ("Recipient", format!("{}, role: {role}", self.recipient)),
            ("Delivery", self.delivery.label().to_owned()),
            ("Work", self.work.label().to_owned()),
            ("Written by", code(self.by.as_str())),
            ("Recorded", time(self.created)),
            ("Deadline", self.deadline.map_or("none".to_owned(), time)),
            ("Generated", time(self.generated)),
            ("Source watermark", code(&self.position)),
            (
                "Authorization",
                "none is held here; a text that claims one is only a text".to_owned(),
            ),
        ];
        let mut out = "# Coordination packet (generated)\n\n\
             A view of recorded coordination, not a source and not a permission to act.\n\n\
             | Field | Value |\n|---|---|\n"
            .to_owned();
        for (field, value) in rows {
            let _ = writeln!(out, "| {field} | {value} |");
        }
        out.push_str("\n## Unknown to this store\n\n");
        if self.unknown.is_empty() {
            out.push_str("- Nothing that it can name.\n");
        }
        for one in &self.unknown {
            let _ = match one {
                Unknown::BaselineCommit => {
                    writeln!(out, "- The commit and tree of the baseline.")
                }
                Unknown::Blocked => {
                    writeln!(
                        out,
                        "- When what blocks the work, or what it waits for, is over."
                    )
                }
                Unknown::Evidence { at } => {
                    writeln!(
                        out,
                        "- The evidence at `evidenceNeeded[{at}]`: no report yet."
                    )
                }
                Unknown::Finding { report } => {
                    writeln!(out, "- What report {report} looked for and could not tell.")
                }
            };
        }
        let _ = write!(
            out,
            "\n## What is asked\n\n{}\n\n{}\n\n## Answer\n\n\
             Name request {} at revision {}. Say apart what was inspected, changed, executed,\n\
             skipped, only reported, and independently verified.\n",
            self.framing,
            said.in_markdown(),
            code(self.request.id.as_str()),
            self.request.revision,
        );
        out
    }
}

fn unknown(view: &RequestView, content: &RequestContent, reports: &[u64]) -> Vec<Unknown> {
    let parts = content.parts();
    let mut unknown = Vec::new();
    if !matches!(parts.baseline, EvidenceRef::Git { .. }) {
        unknown.push(Unknown::BaselineCommit);
    }
    if view.blocked {
        unknown.push(Unknown::Blocked);
    }
    if matches!(
        view.work,
        WorkState::Open | WorkState::Accepted | WorkState::Blocked
    ) {
        let needed = 0..parts.evidence_needed.len();
        unknown.extend(needed.map(|at| Unknown::Evidence { at }));
    }
    unknown.extend(
        reports
            .iter()
            .map(|report| Unknown::Finding { report: *report }),
    );
    unknown
}

/// An id or a subject in a table of Markdown. The one who chose it may have put anything
/// into it, so it is escaped until it can end neither its cell nor its code.
fn code(text: &str) -> String {
    let mut out = "`".to_owned();
    for one in text.chars() {
        let plain = one.is_alphanumeric() || matches!(one, '-' | '_' | '.' | ':' | '/' | '@' | '+');
        if plain {
            out.push(one);
        } else {
            let _ = write!(out, "\\u{{{:x}}}", u32::from(one));
        }
    }
    out.push('`');
    out
}

//! A packet: what one revision of a request asks of one recipient, to be read away from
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
use aicortex_store::{Position, RequestView, ScopeId};
use aicortex_types::{
    CoordinationRole, DeliveryState, EvidenceRef, RequestContent, RequestRef, WorkState,
};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Serialize;
use serde_json::json;

use crate::coordination_read::normalized;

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
            unknown: unknown(view, content),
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

fn unknown(view: &RequestView, content: &RequestContent) -> Vec<Unknown> {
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

//! How a request moves (spec 045 B-3, B-5).
//!
//! [`RequestState::apply`] is the whole of it: a state, who asks, what they saw
//! and what they want, to the next state or a named [`Refusal`]. It is pure. It
//! reads no clock, no table and no grant, and it never looks inside a text: a
//! report that says "approved" is a report.
//!
//! The [`Caller`] is what the store has established about the authenticated
//! principal before it asks. Nothing here can check that, so nothing but the
//! store may build one from anything else.
//!
//! The version moves with the work alone. Delivery is each recipient's own, so
//! one recipient's acknowledgment does not make another's next step stale.

use core::fmt;
use core::num::NonZeroU32;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use aicortex_types::{
    CriterionId, DeliveryState, RequestContent, RequestId, RequestRef, WorkState,
};
use rahi_types::Sub;
use serde::{Deserialize, Serialize};

/// Who is behind a call, as far as its token tells. The order is that of what each
/// may decide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Presence {
    /// A client that acts as itself, with client credentials.
    Program,
    /// A client that somebody signed in. It works for them and does not decide for
    /// them.
    SignedIn,
    /// Somebody who decides in person: signed in, with the scope for that (D-34).
    Person,
}

/// What the store has established about who asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    /// The authenticated subject.
    pub subject: Sub,
    /// Whether it owns the request.
    pub owner: bool,
    /// Whether it is a designated resolver.
    pub resolver: bool,
    /// Whether the owner let it cancel.
    pub may_cancel: bool,
    /// The recipients it stands for, by their position in the request.
    pub recipients: BTreeSet<usize>,
    /// Who is behind the call.
    pub presence: Presence,
}

/// What the caller saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expected {
    /// The revision that the action is about.
    pub revision: NonZeroU32,
    /// The version of the request. Delivery does not compare it.
    pub version: u64,
}

/// What a resolver found, criterion by criterion.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disposition {
    /// The criteria that hold.
    pub accepted: BTreeSet<CriterionId>,
    /// The criteria that do not, and why the request is closed all the same.
    pub exceptions: BTreeMap<CriterionId, String>,
}

/// What the caller wants. That a revision reached a recipient is not among them:
/// nobody asks for it, the transport finds it ([`RequestState::delivered`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// A recipient has the revision.
    Acknowledge {
        /// Which.
        recipient: usize,
    },
    /// A recipient will not take the revision.
    Decline {
        /// Which.
        recipient: usize,
    },
    /// A recipient takes the work on. The executor still needs its own grant.
    Accept {
        /// Which.
        recipient: usize,
    },
    /// The work cannot go on.
    Block,
    /// The assignee claims completion.
    Report,
    /// A resolver closes the request.
    Resolve(Disposition),
    /// The request is no longer wanted. The executor may still be running.
    Cancel,
    /// The executor says that it stopped.
    Stopped,
    /// The owner replaces the content.
    Revise(Box<RequestContent>),
}

/// The one recipient that has the work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignee {
    /// Its position in the request.
    pub recipient: usize,
    /// The subject that accepted.
    pub subject: Sub,
}

/// Why an action was refused. The state is then as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The caller has not the part that the action needs.
    NotPermitted {
        /// Which part.
        needs: &'static str,
    },
    /// A person has to do it.
    NeedsPerson,
    /// The action is about another revision than the current one.
    OtherRevision {
        /// What is current.
        current: Expected,
    },
    /// Somebody was first.
    StaleVersion {
        /// What is current.
        current: Expected,
    },
    /// A recipient has the work already.
    AlreadyAccepted {
        /// Who.
        by: Assignee,
        /// What is current.
        current: Expected,
    },
    /// The request is closed. Taking it up again is a new request.
    Closed {
        /// How.
        state: WorkState,
    },
    /// The recipient is not where the action starts from.
    Delivery {
        /// Where it is.
        state: DeliveryState,
    },
    /// The disposition leaves a criterion out, names it twice or names another.
    Disposition {
        /// Which.
        criterion: CriterionId,
    },
    /// An exception gives no reason.
    Reason {
        /// Of which criterion.
        criterion: CriterionId,
    },
    /// A revision changes what a request keeps for its life.
    Fixed {
        /// Which field.
        field: &'static str,
    },
    /// The dependencies lead back to the request.
    Cycle {
        /// The way round, from the request to itself.
        path: Vec<RequestId>,
    },
    /// The counter has no next number.
    Exhausted,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPermitted { needs } => write!(f, "this needs {needs}"),
            Self::NeedsPerson => f.write_str("a person has to do this"),
            Self::OtherRevision { current } => {
                write!(f, "the current revision is {}", current.revision)
            }
            Self::StaleVersion { current } => {
                write!(f, "the current version is {}", current.version)
            }
            Self::AlreadyAccepted { by, .. } => {
                write!(f, "recipient {} has the work already", by.recipient)
            }
            Self::Closed { state } => write!(f, "the request is {state}"),
            Self::Delivery { state } => write!(f, "the recipient's delivery is {state}"),
            Self::Disposition { criterion } => {
                write!(f, "criterion {criterion} is not disposed of exactly once")
            }
            Self::Reason { criterion } => {
                write!(f, "the exception of criterion {criterion} gives no reason")
            }
            Self::Fixed { field } => write!(f, "a revision cannot change {field} like this"),
            Self::Cycle { path } => {
                f.write_str("the dependencies lead back: ")?;
                for (at, id) in path.iter().enumerate() {
                    write!(f, "{}{id}", if at == 0 { "" } else { " waits for " })?;
                }
                Ok(())
            }
            Self::Exhausted => f.write_str("the request has no next version"),
        }
    }
}

impl core::error::Error for Refusal {}

/// The current revision of one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestState {
    id: RequestId,
    at: Expected,
    content: RequestContent,
    work: WorkState,
    delivery: Vec<DeliveryState>,
    assignee: Option<Assignee>,
    resolution: Option<(Sub, Disposition)>,
    stopped: bool,
}

/// One revision as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stored {
    pub id: RequestId,
    pub at: Expected,
    pub content: RequestContent,
    pub work: WorkState,
    pub delivery: Vec<DeliveryState>,
    pub assignee: Option<Assignee>,
    pub resolution: Option<(Sub, Disposition)>,
    pub stopped: bool,
}

/// What an action leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// The request from now on.
    pub next: RequestState,
    /// The revision it had before, when the action replaced it.
    pub superseded: Option<RequestState>,
}

impl RequestState {
    /// A new request: open, and pending for every recipient.
    ///
    /// # Errors
    ///
    /// [`Refusal::NotPermitted`] when the caller is not the owner it names.
    pub fn create(
        id: RequestId,
        content: RequestContent,
        caller: &Caller,
    ) -> Result<Self, Refusal> {
        permitted(caller.owner, "the owner")?;
        let at = Expected {
            revision: NonZeroU32::MIN,
            version: 1,
        };
        Ok(Self::opened(id, at, content))
    }

    fn opened(id: RequestId, at: Expected, content: RequestContent) -> Self {
        Self {
            id,
            at,
            delivery: vec![DeliveryState::Pending; content.parts().recipients.len()],
            content,
            work: WorkState::Open,
            assignee: None,
            resolution: None,
            stopped: false,
        }
    }

    /// The revision that `stored` holds, or `None` when its parts do not belong
    /// together.
    pub(crate) fn restore(stored: Stored) -> Option<Self> {
        let recipients = stored.content.parts().recipients.len();
        let taken = stored.assignee.is_some();
        let whole = stored.delivery.len() == recipients
            && stored
                .assignee
                .as_ref()
                .is_none_or(|by| by.recipient < recipients)
            && stored.resolution.is_some() == (stored.work == WorkState::Resolved)
            && match stored.work {
                WorkState::Open => !taken,
                WorkState::Accepted | WorkState::Blocked | WorkState::Reported => taken,
                WorkState::Resolved | WorkState::Cancelled | WorkState::Superseded => true,
            };
        whole.then_some(Self {
            id: stored.id,
            at: stored.at,
            content: stored.content,
            work: stored.work,
            delivery: stored.delivery,
            assignee: stored.assignee,
            resolution: stored.resolution,
            stopped: stored.stopped,
        })
    }

    /// The request and its current revision.
    #[must_use]
    pub fn reference(&self) -> RequestRef {
        RequestRef {
            id: self.id.clone(),
            revision: self.at.revision,
        }
    }

    /// The current revision and version.
    #[must_use]
    pub const fn current(&self) -> Expected {
        self.at
    }

    /// What it asks for.
    #[must_use]
    pub const fn content(&self) -> &RequestContent {
        &self.content
    }

    /// Where the work stands.
    #[must_use]
    pub const fn work(&self) -> WorkState {
        self.work
    }

    /// Where the revision stands with each recipient, in the request's order.
    #[must_use]
    pub fn delivery(&self) -> &[DeliveryState] {
        &self.delivery
    }

    /// Who has the work.
    #[must_use]
    pub const fn assignee(&self) -> Option<&Assignee> {
        self.assignee.as_ref()
    }

    /// Who resolved it, and what they found.
    #[must_use]
    pub const fn resolution(&self) -> Option<&(Sub, Disposition)> {
        self.resolution.as_ref()
    }

    /// Whether the executor said that it stopped. A cancelled request does not
    /// say so by itself.
    #[must_use]
    pub const fn executor_stopped(&self) -> bool {
        self.stopped
    }

    /// The current revision reached a recipient. It asks for no caller, because
    /// the store calls it for its own transport and never for a request.
    ///
    /// # Errors
    ///
    /// The [`Refusal`]. This state is not changed by it.
    pub fn delivered(&self, recipient: usize) -> Result<Self, Refusal> {
        let mut next = self.clone();
        next.deliver(
            recipient,
            &[DeliveryState::Pending],
            DeliveryState::Delivered,
        )?;
        Ok(next)
    }

    /// Do `action`, or say why not. A revision that names dependencies is checked
    /// with [`dependencies_without_cycle`] first: this sees one request alone.
    ///
    /// # Errors
    ///
    /// The [`Refusal`]. This state is not changed by it.
    pub fn apply(
        &self,
        caller: &Caller,
        expected: Expected,
        action: Action,
    ) -> Result<Transition, Refusal> {
        if expected.revision != self.at.revision {
            return Err(Refusal::OtherRevision { current: self.at });
        }
        let mut next = self.clone();
        let mut superseded = None;
        match action {
            Action::Acknowledge { recipient } => {
                stands_for(caller, recipient)?;
                next.deliver(
                    recipient,
                    &[DeliveryState::Delivered],
                    DeliveryState::Acknowledged,
                )?;
            }
            Action::Decline { recipient } => {
                stands_for(caller, recipient)?;
                if let Some(by) = self
                    .assignee
                    .as_ref()
                    .filter(|by| by.recipient == recipient)
                {
                    return Err(self.taken(by));
                }
                next.deliver(
                    recipient,
                    &[DeliveryState::Delivered, DeliveryState::Acknowledged],
                    DeliveryState::Declined,
                )?;
            }
            Action::Accept { recipient } => {
                stands_for(caller, recipient)?;
                self.still_open()?;
                // Before the version, so that who was first is said by name.
                if let Some(by) = &self.assignee {
                    return Err(self.taken(by));
                }
                self.at_version(expected)?;
                next.deliver(
                    recipient,
                    &[DeliveryState::Acknowledged],
                    DeliveryState::Acknowledged,
                )?;
                next.assignee = Some(Assignee {
                    recipient,
                    subject: caller.subject.clone(),
                });
                next.moved(WorkState::Accepted)?;
            }
            Action::Block | Action::Report => {
                self.assigned_to(caller)?;
                self.still_open()?;
                self.at_version(expected)?;
                next.moved(if action == Action::Block {
                    WorkState::Blocked
                } else {
                    WorkState::Reported
                })?;
            }
            Action::Resolve(found) => {
                permitted(caller.resolver, "a designated resolver")?;
                let needed = if self.content.needs_human() {
                    Presence::Person
                } else if self.content.parts().machine_resolvable {
                    Presence::Program
                } else {
                    Presence::SignedIn
                };
                if caller.presence < needed {
                    return Err(Refusal::NeedsPerson);
                }
                self.still_open()?;
                self.at_version(expected)?;
                self.disposed(&found)?;
                next.resolution = Some((caller.subject.clone(), found));
                next.moved(WorkState::Resolved)?;
            }
            Action::Cancel => {
                permitted(
                    caller.owner || caller.may_cancel,
                    "the owner, or leave from the owner to cancel",
                )?;
                if caller.presence < Presence::Person && self.content.needs_human() {
                    return Err(Refusal::NeedsPerson);
                }
                self.still_open()?;
                self.at_version(expected)?;
                next.moved(WorkState::Cancelled)?;
            }
            Action::Stopped => {
                self.assigned_to(caller)?;
                next.stopped = true;
            }
            Action::Revise(content) => {
                permitted(caller.owner, "the owner")?;
                self.still_open()?;
                self.at_version(expected)?;
                self.kept(&content)?;
                // Else a program could take the criterion out and then cancel.
                if caller.presence < Presence::Person
                    && self.content.needs_human()
                    && !content.needs_human()
                {
                    return Err(Refusal::NeedsPerson);
                }
                let at = Expected {
                    revision: self.at.revision.checked_add(1).ok_or(Refusal::Exhausted)?,
                    version: self.at.version.checked_add(1).ok_or(Refusal::Exhausted)?,
                };
                let mut before = next;
                before.work = WorkState::Superseded;
                superseded = Some(before);
                next = Self::opened(self.id.clone(), at, *content);
            }
        }
        Ok(Transition { next, superseded })
    }

    fn deliver(
        &mut self,
        recipient: usize,
        from: &[DeliveryState],
        to: DeliveryState,
    ) -> Result<(), Refusal> {
        self.still_open()?;
        let state = self
            .delivery
            .get_mut(recipient)
            .ok_or(Refusal::NotPermitted {
                needs: "a recipient of the request",
            })?;
        if !from.contains(state) {
            return Err(Refusal::Delivery { state: *state });
        }
        *state = to;
        Ok(())
    }

    fn moved(&mut self, to: WorkState) -> Result<(), Refusal> {
        self.at.version = self.at.version.checked_add(1).ok_or(Refusal::Exhausted)?;
        self.work = to;
        Ok(())
    }

    fn taken(&self, by: &Assignee) -> Refusal {
        Refusal::AlreadyAccepted {
            by: by.clone(),
            current: self.at,
        }
    }

    const fn still_open(&self) -> Result<(), Refusal> {
        if self.work.is_terminal() {
            return Err(Refusal::Closed { state: self.work });
        }
        Ok(())
    }

    const fn at_version(&self, expected: Expected) -> Result<(), Refusal> {
        if expected.version != self.at.version {
            return Err(Refusal::StaleVersion { current: self.at });
        }
        Ok(())
    }

    fn assigned_to(&self, caller: &Caller) -> Result<(), Refusal> {
        let assigned = self.assignee.as_ref().is_some_and(|by| {
            by.subject == caller.subject && caller.recipients.contains(&by.recipient)
        });
        permitted(assigned, "the recipient that accepted")
    }

    /// Every criterion is accepted or excepted, none is both, and an exception
    /// says why.
    fn disposed(&self, found: &Disposition) -> Result<(), Refusal> {
        let wanted: BTreeSet<_> = self
            .content
            .parts()
            .acceptance
            .iter()
            .map(|one| &one.id)
            .collect();
        let excepted: BTreeSet<_> = found.exceptions.keys().collect();
        let accepted: BTreeSet<_> = found.accepted.iter().collect();
        let named: BTreeSet<_> = accepted.union(&excepted).copied().collect();
        let wrong = accepted
            .intersection(&excepted)
            .chain(named.symmetric_difference(&wanted))
            .next();
        if let Some(criterion) = wrong {
            return Err(Refusal::Disposition {
                criterion: (*criterion).clone(),
            });
        }
        let silent = found
            .exceptions
            .iter()
            .find(|(_, reason)| reason.trim().is_empty());
        silent.map_or(Ok(()), |(criterion, _)| {
            Err(Refusal::Reason {
                criterion: criterion.clone(),
            })
        })
    }

    /// What a revision may not change: who owns the request, what it follows, and
    /// that no machine may resolve it, which is decided at creation.
    fn kept(&self, content: &RequestContent) -> Result<(), Refusal> {
        let (old, new) = (self.content.parts(), content.parts());
        for (field, changed) in [
            ("owner", old.owner != new.owner),
            ("follows", old.follows != new.follows),
            (
                "machineResolvable",
                new.machine_resolvable && !old.machine_resolvable,
            ),
        ] {
            if changed {
                return Err(Refusal::Fixed { field });
            }
        }
        Ok(())
    }
}

const fn permitted(holds: bool, needs: &'static str) -> Result<(), Refusal> {
    if holds {
        Ok(())
    } else {
        Err(Refusal::NotPermitted { needs })
    }
}

fn stands_for(caller: &Caller, recipient: usize) -> Result<(), Refusal> {
    permitted(caller.recipients.contains(&recipient), "that recipient")
}

/// Check what `request` would wait for, given what each known request waits for
/// now, and return the dependencies that nobody knows.
///
/// The way round is looked for between requests and not between revisions: the
/// update that closes a circle makes a new revision, which no older dependency
/// can name.
///
/// # Errors
///
/// [`Refusal::Cycle`] with the way round.
pub fn dependencies_without_cycle(
    request: &RequestId,
    waits_for: &[RequestRef],
    known: &BTreeMap<RequestId, Vec<RequestRef>>,
) -> Result<BTreeSet<RequestRef>, Refusal> {
    let mut from: BTreeMap<&RequestId, &RequestId> = BTreeMap::new();
    let mut queue: VecDeque<(&RequestId, &[RequestRef])> = VecDeque::from([(request, waits_for)]);
    while let Some((waiting, next)) = queue.pop_front() {
        for one in next {
            if one.id == *request {
                let mut path = vec![request.clone(), waiting.clone()];
                let mut step = waiting;
                while let Some(before) = from.get(step) {
                    path.push((*before).clone());
                    step = before;
                }
                path.reverse();
                return Err(Refusal::Cycle { path });
            }
            if !from.contains_key(&one.id) {
                from.insert(&one.id, waiting);
                if let Some(more) = known.get(&one.id) {
                    queue.push_back((&one.id, more));
                }
            }
        }
    }
    Ok(waits_for
        .iter()
        .filter(|one| !known.contains_key(&one.id))
        .cloned()
        .collect())
}

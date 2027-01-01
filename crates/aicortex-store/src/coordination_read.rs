//! How a consumer reads the coordination of a scope and catches up (spec 045 B-4,
//! D-27, D-28).
//!
//! A consumer takes a [`CoordinationReader::snapshot`], reads the
//! [`CoordinationReader::changes`] after its position, fetches what concerns it and
//! confirms what it applied. Nothing rests on a wakeup. A position that cannot be
//! read on from is answered with [`Read::Reset`], never with an empty page.
//!
//! Each answer comes from one statement, which reads the grants with what they let
//! the caller see. So a grant that is taken away meanwhile holds for all of an
//! answer or for none of it. No read moves the scope's head: a delivery and a
//! cursor are the state of a transport and no event (B-2).

use core::fmt;
use core::str::FromStr;
use std::collections::BTreeSet;

use aicortex_types::coordination_finding::UNKNOWN;
use aicortex_types::{
    CaseId, CoordinationKind, CoordinationRole, DeliveryState, EventRef, RequestContent, RequestId,
    RequestRef, RunId, Scope, WorkState,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::coordination_findings::seen as sees_finding;
use crate::coordination_fold::Presence;
use crate::coordination_grants::checked_name;
use crate::coordination_history::Claim;
use crate::coordination_plans::ask;
use crate::coordination_repo::{
    Denial, MAX_ATTEMPTS, Sender, broken, count, project, read_count, read_json,
};
use crate::scope_repo::seconds_to_sql;
use crate::{ScopeId, hex_digest};

/// The most changes of one page.
pub const MAX_CHANGES: u32 = 100;
/// The most consumers that one subject and client name in a scope.
pub const MAX_CONSUMERS: u32 = 16;
/// The most requests whose events one call of [`CoordinationReader::prune`] removes.
const PRUNE_BATCH: u32 = 100;
/// The hex digits by which a position names what its reader could see.
const VIEW_DIGITS: usize = 16;

/// The caller's grants, and whether it sees the whole scope (D-27).
/// `?1` to `?3` are the scope, the subject and the client; `?4` is whether the
/// caller is the owner of the scope, there as a person.
const MINE: &str = "mine (role, repository) AS (
        SELECT role, repository FROM coordination_grant
        WHERE scope_id = ?1 AND subject = ?2 AND client IN ('', ?3)),
    sees (everything) AS (
        SELECT ?4 = 1 OR EXISTS (SELECT 1 FROM mine WHERE role IN ('owner', 'resolver')))";

/// The repositories that the caller receives for.
pub(crate) const MY_REPOSITORIES: &str = "(SELECT repository FROM mine WHERE role = 'recipient')";

/// The states of a request that is not closed.
pub(crate) const NOT_CLOSED: &str = "('open', 'accepted', 'blocked', 'reported')";

/// A place in the order of a scope, as one reader may use it.
///
/// It names the scope's epoch and what its reader could see. So it does not serve
/// in another scope, after an erasure, or once the reader's grants are others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    epoch: String,
    seq: u64,
    view: String,
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.view, self.seq, self.epoch)
    }
}

impl FromStr for Position {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let mut parts = text.splitn(3, '.');
        let read = (|| {
            let view = parts.next()?.to_owned();
            let seq = parts.next()?.parse().ok()?;
            let epoch = parts.next()?.to_owned();
            Some(Self { epoch, seq, view })
        })();
        read.ok_or_else(|| Error::Validation("this is no position".to_owned()))
    }
}

/// What came of reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read<T> {
    /// It.
    Found(T),
    /// The position cannot be read on from. A snapshot gives a new one.
    Reset {
        /// Up to here, events may have been removed.
        watermark: u64,
    },
    /// The caller may not, or it does not exist for it.
    Refused(Denial),
}

/// One event, without the text of anything.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Change {
    /// The place in the scope's order.
    pub seq: u64,
    /// The subject that sent it.
    pub by: Sub,
    /// Its identity at its source.
    pub event: EventRef,
    /// What happened.
    pub kind: CoordinationKind,
    /// The conversation it belongs to.
    pub conversation: CaseId,
    /// The revision it is about.
    pub request: Option<RequestRef>,
    /// The version it led to. A report leads to none.
    pub version: Option<u64>,
    /// Where the work stood then.
    pub work: Option<WorkState>,
    /// The run that sent it.
    pub run: Option<RunId>,
    /// When it was recorded.
    pub recorded: UnixSeconds,
    /// Whether it is history that its sender imported (D-45).
    #[serde(deserialize_with = "flag")]
    pub archived: bool,
    /// What the archive says of it, unless that was erased.
    pub claim: Option<Claim>,
}

/// Changes in their order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    /// At most [`MAX_CHANGES`].
    pub changes: Vec<Change>,
    /// Where to read on, and what to confirm once these are applied.
    pub next: Position,
    /// Whether there are more now.
    pub more: bool,
}

/// Where one recipient of a revision stands.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Delivery {
    /// Its position in the request.
    pub recipient: usize,
    /// Its repository.
    pub repository: String,
    /// Whether the caller stands for it.
    pub mine: bool,
    /// The state.
    pub state: DeliveryState,
    /// Since when.
    pub changed: UnixSeconds,
    /// How often its recipients were woken again.
    pub attempts: u32,
    /// Whether nobody is woken for it any more, because nobody came.
    pub dead: bool,
}

/// One revision of a request, without its text.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RequestView {
    /// Which.
    pub request: RequestRef,
    /// Its version.
    pub version: u64,
    /// Where the work stands.
    pub work: WorkState,
    /// The conversation it belongs to.
    pub conversation: CaseId,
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
    /// What wrote this revision, by its own word.
    pub producer: Option<String>,
    /// Whether its work is blocked, or it waits for a request that is not resolved. One
    /// that the caller does not see counts as not resolved, so that this tells nothing
    /// of it.
    #[serde(deserialize_with = "flag")]
    pub blocked: bool,
    /// Whether an open request that the caller sees waits for it.
    #[serde(deserialize_with = "flag")]
    pub blocking: bool,
    /// Its recipients. A caller that is one of them sees only its own.
    pub deliveries: Vec<Delivery>,
}

/// A truth value as SQLite has it.
fn flag<'de, D: serde::Deserializer<'de>>(from: D) -> Result<bool, D::Error> {
    u8::deserialize(from).map(|flag| flag == 1)
}

/// Every request that the caller sees and that is not closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// In the order they were written. One that is absent is closed.
    pub requests: Vec<RequestView>,
    /// Whether the caller holds a resolver's grant.
    pub resolves: bool,
    /// The place at which this was so.
    pub position: Position,
}

/// One revision with what it asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetched {
    /// Where it stands.
    pub view: RequestView,
    /// What it asks for, as it was sent and not normalized (D-8).
    pub content: RequestContent,
}

/// The kinds by which a recipient or its executor answers a request, as a step or as a
/// report. They move no packet (D-48); every other kind does.
pub const ANSWERS: [CoordinationKind; 6] = [
    CoordinationKind::DeliveryAcknowledged,
    CoordinationKind::DeliveryDeclined,
    CoordinationKind::WorkAccepted,
    CoordinationKind::WorkBlocked,
    CoordinationKind::WorkReported,
    CoordinationKind::ExecutorStopped,
];

/// What a dispatch has to know of an open request besides the request itself (D-48).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Moved {
    /// Which.
    pub request: RequestId,
    /// Whether what it asks for, what it waits for or the evidence about it moved.
    #[serde(deserialize_with = "flag")]
    pub moved: bool,
    /// The reports about it whose finding stands and has the value `unknown`.
    pub unknown: Vec<u64>,
}

/// Reads the coordination of a scope.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoordinationReader;

impl CoordinationReader {
    /// Every request that is not closed, and the position to read on from.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project; the store's error;
    /// [`Error::Integrity`] for a row that does not read.
    pub async fn snapshot(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        consumer: &str,
    ) -> Result<Read<Snapshot>, Error> {
        let desk = Desk::new(store, scope, by, consumer)?;
        if let Err(denial) = checked_name("consumer", consumer) {
            return Ok(Read::Refused(denial));
        }
        let found = format!(
            "SELECT json_group_array(json_object('view', {}, 'seq', ({})))
             FROM coordination_request r
             WHERE r.scope_id = ?1 AND r.work IN {NOT_CLOSED} AND {}",
            view_of("r"),
            written("r"),
            visible("r.request_id"),
        );
        for _ in 0..MAX_ATTEMPTS {
            let seen = match desk.look(&found, vec![]).await? {
                Ok(seen) => seen,
                Err(denial) => return Ok(Read::Refused(denial)),
            };
            let position = seen.position(seen.head);
            match desk.served(&seen, &position).await? {
                Ok(true) => {}
                Ok(false) => continue,
                Err(denial) => return Ok(Read::Refused(denial)),
            }
            let mut requests: Vec<Written> = seen.read()?.ok_or_else(broken)?;
            // Not by the time of recording, which several share.
            requests.sort_by_key(|one| one.seq);
            return Ok(Read::Found(Snapshot {
                requests: requests.into_iter().map(|one| one.view).collect(),
                resolves: seen.resolves,
                position,
            }));
        }
        Ok(Read::Refused(Denial::Busy))
    }

    /// Whether the caller sees every request of the scope: its owner, there as a person,
    /// or whoever has an owner's or a resolver's grant. No scope but a project has any.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn sees_all(store: &StoreHandle, scope: &Scope, by: &Sender) -> Result<bool, Error> {
        if project(scope).is_err() {
            return Ok(false);
        }
        let all = "SELECT 'all' FROM sees WHERE everything";
        let seen = look_at(store, scope, by, all, vec![]).await?;
        Ok(seen.is_ok_and(|all| all.is_some()))
    }

    /// What happened after `after`, or after what this consumer confirmed last. A
    /// report is also shown to its own sender (D-37).
    /// The same position gives the same changes again.
    ///
    /// # Errors
    ///
    /// As [`CoordinationReader::snapshot`].
    pub async fn changes(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        consumer: &str,
        after: Option<&Position>,
        limit: u32,
    ) -> Result<Read<Changes>, Error> {
        let desk = Desk::new(store, scope, by, consumer)?;
        if let Err(denial) = checked_name("consumer", consumer) {
            return Ok(Read::Refused(denial));
        }
        let limit = limit.clamp(1, MAX_CHANGES);
        let found = format!(
            "SELECT json_group_array(json_object('seq', seq, 'by', subject,
                 'event', json_object('source', source, 'id', event_id), 'kind', kind,
                 'conversation', conversation, 'version', version, 'work', work, 'run', run,
                 'request', json(CASE WHEN request_id IS NOT NULL THEN
                     json_object('id', request_id, 'revision', revision) END),
                 'recorded', recorded, 'archived', archived,
                 'claim', json((SELECT json_object('by', h.said_by, 'client', h.said_client,
                         'seq', h.said_seq, 'recorded', h.said_recorded,
                         'revision', h.said_revision, 'version', h.said_version,
                         'work', h.said_work)
                     FROM coordination_history h WHERE h.scope_id = ?1 AND h.seq = n.seq))))
             FROM (SELECT * FROM coordination_event e
                 WHERE e.scope_id = ?1 AND e.seq > COALESCE(?6, c.confirmed)
                     AND ({} OR (e.version IS NULL AND e.subject = ?2 AND e.client = ?3))
                 ORDER BY e.seq LIMIT ?7) n",
            visible("e.request_id"),
        );
        for _ in 0..MAX_ATTEMPTS {
            let from = match after {
                Some(after) => Value::Integer(count(after.seq)?),
                None => Value::Null,
            };
            // One more than asked for tells whether there are more.
            let with = vec![from, Value::from(limit.saturating_add(1))];
            let seen = match desk.look(&found, with).await? {
                Ok(seen) => seen,
                Err(denial) => return Ok(Read::Refused(denial)),
            };
            let from = after.cloned().or_else(|| seen.confirmed());
            if !from.is_some_and(|from| seen.serves(&from)) {
                return Ok(seen.reset());
            }
            let mut changes: Vec<Change> = seen.read()?.ok_or_else(broken)?;
            changes.sort_by_key(|change| change.seq);
            let limit = usize::try_from(limit).unwrap_or(usize::MAX);
            let more = changes.len() > limit;
            changes.truncate(limit);
            let end = match changes.last() {
                Some(last) if more => last.seq,
                _ => seen.head,
            };
            let next = seen.position(end);
            match desk.served(&seen, &next).await? {
                Ok(true) => {
                    return Ok(Read::Found(Changes {
                        changes,
                        next,
                        more,
                    }));
                }
                Ok(false) => {}
                Err(denial) => return Ok(Read::Refused(denial)),
            }
        }
        Ok(Read::Refused(Denial::Busy))
    }

    /// What moved after `after` in the open requests that the caller sees. Without a
    /// position everything did.
    ///
    /// Every event about a request moves it but for the kinds in [`ANSWERS`], so one that
    /// is added later does until it is named there. A step of a request that it waits for
    /// moves it by the same rule. So does what stands about a thing that was found about
    /// it: a finding that is no answer, a conflict, and a settlement. The caller is told
    /// of none of these that it does not see, and imported history moves nothing.
    ///
    /// # Errors
    ///
    /// As [`CoordinationReader::snapshot`].
    pub async fn moved(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        after: Option<&Position>,
    ) -> Result<Read<Vec<Moved>>, Error> {
        let desk = Desk::new(store, scope, by, "")?;
        let answers = ANSWERS.map(|kind| format!("'{kind}'")).join(", ");
        let moves = format!("e.seq > ?6 AND e.archived = 0 AND e.kind NOT IN ({answers})");
        let found = format!(
            "SELECT json_group_array(json_object('request', r.request_id,
                 'moved', ?6 IS NULL OR EXISTS (
                     SELECT 1 FROM coordination_event e
                     WHERE e.scope_id = ?1 AND e.request_id = r.request_id AND {moves})
                 OR EXISTS (
                     SELECT 1 FROM coordination_dependency w JOIN coordination_event e
                         ON e.scope_id = w.scope_id AND e.request_id = w.on_request
                     WHERE w.scope_id = ?1 AND w.request_id = r.request_id
                         AND w.revision = r.revision AND e.version IS NOT NULL
                         AND {moves} AND {})
                 OR EXISTS (
                     SELECT 1 FROM coordination_finding f JOIN coordination_finding n
                         ON n.scope_id = f.scope_id AND n.about = f.about
                     WHERE f.scope_id = ?1 AND f.request_id = r.request_id AND n.seq > ?6
                         AND {} AND (NOT EXISTS (SELECT 1 FROM coordination_event e
                                 WHERE e.scope_id = ?1 AND e.seq = n.seq
                                     AND e.kind IN ({answers}))
                             OR (n.stands = 1 AND EXISTS (SELECT 1 FROM coordination_finding o
                                 WHERE o.scope_id = ?1 AND o.about = n.about AND o.stands = 1
                                     AND (o.seq, o.place) <> (n.seq, n.place) AND {}))))
                 OR EXISTS (
                     SELECT 1 FROM coordination_finding f JOIN coordination_settlement s
                         ON s.scope_id = f.scope_id AND s.about = f.about
                     WHERE f.scope_id = ?1 AND f.request_id = r.request_id AND s.seq > ?6
                         AND NOT EXISTS (SELECT 1 FROM coordination_settlement t
                             JOIN coordination_finding x ON x.scope_id = t.scope_id
                                 AND x.seq = t.finding_seq AND x.place = t.finding_place
                             WHERE t.scope_id = ?1 AND t.seq = s.seq AND NOT {})),
                 'unknown', json((SELECT json_group_array(DISTINCT f.seq)
                     FROM coordination_finding f INDEXED BY coordination_finding_request
                     WHERE f.scope_id = ?1 AND f.request_id = r.request_id
                         AND f.stands = 1 AND f.value = '{UNKNOWN}'))))
             FROM coordination_request r
             WHERE r.scope_id = ?1 AND r.work IN {NOT_CLOSED} AND {}",
            visible("w.on_request"),
            sees_finding("n"),
            sees_finding("o"),
            sees_finding("x"),
            visible("r.request_id"),
        );
        let from = after.map(|after| count(after.seq)).transpose()?;
        let with = vec![from.map_or(Value::Null, Value::Integer)];
        let seen = match desk.look(&found, with).await? {
            Ok(seen) => seen,
            Err(denial) => return Ok(Read::Refused(denial)),
        };
        if after.is_some_and(|after| !seen.serves(after)) {
            return Ok(seen.reset());
        }
        let mut moved: Vec<Moved> = seen.read()?.ok_or_else(broken)?;
        for one in &mut moved {
            one.unknown.sort_unstable();
        }
        Ok(Read::Found(moved))
    }

    /// What a revision asks for. This is what delivers it to the recipients that
    /// the caller stands for (D-28), and that is recorded before the text is read.
    /// Fetching again returns the same and changes nothing.
    ///
    /// # Errors
    ///
    /// As [`CoordinationReader::snapshot`].
    pub async fn fetch(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        request: &RequestRef,
        now: UnixSeconds,
    ) -> Result<Read<Fetched>, Error> {
        #[derive(Deserialize)]
        struct Found {
            view: RequestView,
            content: Option<String>,
            waiting: u64,
            erased: u64,
        }
        let desk = Desk::new(store, scope, by, "")?;
        let of = [
            Value::from(request.id.as_str()),
            Value::from(request.revision.get()),
        ];
        let addressed = format!(
            "SELECT 1 FROM coordination_delivery a WHERE a.scope_id = ?1
                 AND a.request_id = ?6 AND a.revision = ?7
                 AND a.repository IN {MY_REPOSITORIES}"
        );
        let found = format!(
            "SELECT json_object('view', {}, 'content', CAST(o.bytes AS TEXT),
                 'erased', r.erased IS NOT NULL, 'waiting', r.work IN {NOT_CLOSED}
                     AND EXISTS ({addressed} AND a.state = 'pending'))
             FROM coordination_request r LEFT JOIN coordination_object o
                 ON o.scope_id = r.scope_id AND o.object_id = r.content
             WHERE r.scope_id = ?1 AND r.request_id = ?6 AND r.revision = ?7
                 AND ((SELECT everything FROM sees) OR EXISTS ({addressed}))",
            view_of("r"),
        );
        for _ in 0..MAX_ATTEMPTS {
            let seen = match desk.look(&found, of.to_vec()).await? {
                Ok(seen) => seen,
                Err(denial) => return Ok(Read::Refused(denial)),
            };
            let Some(Found {
                view,
                content,
                waiting,
                erased,
            }) = seen.read()?
            else {
                return Ok(Read::Refused(Denial::UnknownRequest));
            };
            if erased == 1 {
                return Ok(Read::Refused(Denial::Erased));
            }
            if waiting == 0 {
                let content = read_json(&content.ok_or_else(broken)?)?;
                return Ok(Read::Found(Fetched { view, content }));
            }
            // Every condition is looked at again, because this moves no head.
            let mut values = desk.caller();
            values.push(Value::Integer(seconds_to_sql(now)));
            values.extend(of.clone());
            desk.write(
                "UPDATE coordination_delivery SET state = 'delivered', changed = ?4,
                     due = NULL, dead = 0
                 WHERE scope_id = ?1 AND request_id = ?5 AND revision = ?6 AND state = 'pending'
                     AND repository IN (SELECT repository FROM coordination_grant
                         WHERE scope_id = ?1 AND subject = ?2 AND client IN ('', ?3)
                             AND role = 'recipient')
                     AND EXISTS (SELECT 1 FROM coordination_request r WHERE r.scope_id = ?1
                         AND r.request_id = ?5 AND r.revision = ?6
                         AND r.work IN ('open', 'accepted', 'blocked', 'reported'))",
                values,
            )
            .await?;
        }
        Ok(Read::Refused(Denial::Busy))
    }

    /// Record that this consumer applied everything up to `position`, and return
    /// the last place it confirmed. An earlier position than that changes nothing.
    ///
    /// Refused beyond what it was served, and past a revision that is for the
    /// caller and that nobody fetched. The store cannot tell that a consumer did
    /// not apply what it fetched: one that confirmed too early reads again from
    /// where it was.
    ///
    /// # Errors
    ///
    /// As [`CoordinationReader::snapshot`].
    pub async fn confirm(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        consumer: &str,
        position: &Position,
    ) -> Result<Read<Position>, Error> {
        let desk = Desk::new(store, scope, by, consumer)?;
        if let Err(denial) = checked_name("consumer", consumer) {
            return Ok(Read::Refused(denial));
        }
        let at = Value::Integer(count(position.seq)?);
        let found = format!(
            "SELECT json_object('id', e.request_id, 'revision', e.revision)
             FROM coordination_event e
             JOIN coordination_request r ON r.scope_id = e.scope_id
                 AND r.request_id = e.request_id AND r.revision = e.revision
             JOIN coordination_delivery d ON d.scope_id = e.scope_id
                 AND d.request_id = e.request_id AND d.revision = e.revision
             WHERE e.scope_id = ?1 AND e.seq <= ?6 AND e.version IS NOT NULL
                 AND e.kind IN ('request-created', 'request-revised')
                 AND r.work IN {NOT_CLOSED} AND d.state = 'pending'
                 AND d.repository IN {MY_REPOSITORIES}
             ORDER BY e.seq LIMIT 1"
        );
        for _ in 0..MAX_ATTEMPTS {
            let seen = match desk.look(&found, vec![at.clone()]).await? {
                Ok(seen) => seen,
                Err(denial) => return Ok(Read::Refused(denial)),
            };
            let Some(confirmed) = seen.confirmed().filter(|_| seen.serves(position)) else {
                return Ok(seen.reset());
            };
            if position.seq > seen.served {
                return Ok(Read::Refused(Denial::NotServed));
            }
            if position.seq <= confirmed.seq {
                return Ok(Read::Found(confirmed));
            }
            if let Some(request) = seen.read()? {
                return Ok(Read::Refused(Denial::NotFetched(request)));
            }
            let mut values = desk.caller();
            values.extend([
                Value::from(consumer),
                Value::from(position.epoch.as_str()),
                Value::from(position.view.as_str()),
                at.clone(),
            ]);
            let done = desk
                .write(
                    "UPDATE coordination_cursor SET confirmed = MAX(confirmed, ?7)
                     WHERE scope_id = ?1 AND subject = ?2 AND client = ?3 AND consumer = ?4
                         AND epoch = ?5 AND view = ?6 AND served >= ?7",
                    values,
                )
                .await?;
            if done == 1 {
                return Ok(Read::Found(position.clone()));
            }
        }
        Ok(Read::Refused(Denial::Busy))
    }

    /// Forget a consumer of the caller's, which makes room for another. It says
    /// whether there was one.
    ///
    /// # Errors
    ///
    /// As [`CoordinationReader::snapshot`].
    pub async fn forget(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        consumer: &str,
    ) -> Result<Read<bool>, Error> {
        let desk = Desk::new(store, scope, by, consumer)?;
        if let Err(denial) = checked_name("consumer", consumer) {
            return Ok(Read::Refused(denial));
        }
        let mut values = desk.caller();
        values.push(Value::from(consumer));
        let sql = "DELETE FROM coordination_cursor
            WHERE scope_id = ?1 AND subject = ?2 AND client = ?3 AND consumer = ?4";
        Ok(Read::Found(desk.write(sql, values).await? == 1))
    }

    /// Remove the events of requests that were closed before a time, with the bytes
    /// they arrived in, and raise the watermark to the last one removed. It returns
    /// how many it removed; the caller asks again until that is none.
    ///
    /// Requests and what they ask for stay, so an id is not used twice. No consumer
    /// holds this back. It asks for no permission, and nothing calls it until the
    /// owner sets a period (D-27).
    ///
    /// # Errors
    ///
    /// As [`CoordinationReader::snapshot`].
    pub async fn prune(
        store: &StoreHandle,
        scope: &Scope,
        closed_before: UnixSeconds,
    ) -> Result<u64, Error> {
        project(scope)?;
        // The same requests in each statement: only the last one removes what this
        // looks for.
        let closed = format!(
            "scope_id = ?1 AND request_id IN (
                 SELECT DISTINCT e.request_id FROM coordination_event e
                 WHERE e.scope_id = ?1 AND EXISTS (SELECT 1 FROM coordination_request r
                         WHERE r.scope_id = ?1 AND r.request_id = e.request_id)
                     AND NOT EXISTS (SELECT 1 FROM coordination_request r
                         WHERE r.scope_id = ?1 AND r.request_id = e.request_id
                             AND (r.work IN {NOT_CLOSED} OR r.changed >= ?2))
                 ORDER BY e.request_id LIMIT ?3)"
        );
        let values = vec![
            Value::from(&ScopeId::of(scope)),
            Value::Integer(seconds_to_sql(closed_before)),
            Value::from(PRUNE_BATCH),
        ];
        let statements = [
            format!(
                "UPDATE coordination_head SET pruned = MAX(pruned, COALESCE(
                     (SELECT MAX(seq) FROM coordination_event WHERE {closed}), 0))
                 WHERE scope_id = ?1"
            ),
            // What was found outlives its report (D-40).
            format!("UPDATE coordination_finding SET original = NULL WHERE {closed}"),
            format!(
                "DELETE FROM coordination_object WHERE scope_id = ?1 AND object_id IN (
                     SELECT original FROM coordination_event WHERE {closed})"
            ),
            format!("DELETE FROM coordination_event WHERE {closed}"),
        ];
        let statements = statements
            .into_iter()
            .map(|sql| Statement::with_params(sql, values.clone()))
            .collect();
        let done = store.txn(statements).await?;
        Ok(done.last().map_or(0, |events| events.rows_affected))
    }
}

/// The bytes of an object as text, as an archive carries them: padded base64.
#[must_use]
pub fn as_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// The bytes that padded base64 stands for. `None` when `text` is none.
#[must_use]
pub fn from_base64(text: &str) -> Option<Vec<u8>> {
    STANDARD.decode(text).ok()
}

/// What `found` selects for a caller that keeps no place, read with its grants. Its
/// own parameters start at `?6`.
pub(crate) async fn look_at(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    found: &str,
    with: Vec<Value>,
) -> Result<Result<Option<String>, Denial>, Error> {
    let desk = Desk::new(store, scope, by, "")?;
    Ok(desk.look(found, with).await?.map(|seen| seen.found))
}

/// Whether the caller sees the request that `id` names: it sees everything, or one
/// of its repositories was addressed in any revision.
pub(crate) fn visible(id: &str) -> String {
    format!(
        "((SELECT everything FROM sees) OR EXISTS (SELECT 1 FROM coordination_delivery v
             WHERE v.scope_id = ?1 AND v.request_id = {id}
                 AND v.repository IN {MY_REPOSITORIES}))"
    )
}

/// One open revision, and the number of the event that wrote it. The events of an open
/// request are never removed.
#[derive(Deserialize)]
struct Written {
    view: RequestView,
    seq: u64,
}

/// The number of the event that wrote the revision of the row `r`.
fn written(r: &str) -> String {
    format!(
        "SELECT MIN(e.seq) FROM coordination_event e
         WHERE e.scope_id = ?1 AND e.request_id = {r}.request_id AND e.revision = {r}.revision
             AND e.kind IN ('request-created', 'request-revised') AND e.version IS NOT NULL"
    )
}

/// A [`RequestView`] of the row `r`, as JSON.
fn view_of(r: &str) -> String {
    let content = format!(
        "SELECT CAST(o.bytes AS TEXT) AS said FROM coordination_object o
         WHERE o.scope_id = ?1 AND o.object_id = {r}.content"
    );
    // The bytes are a sender's own, so they need not be JSON for this.
    let producer = format!(
        "SELECT CASE WHEN json_valid(CAST(o.bytes AS TEXT)) THEN
             CAST(o.bytes AS TEXT) ->> '$.event.data.producer.name' END
         FROM coordination_event e JOIN coordination_object o
             ON o.scope_id = e.scope_id AND o.object_id = e.original
         WHERE e.scope_id = ?1 AND e.request_id = {r}.request_id AND e.revision = {r}.revision
             AND e.kind IN ('request-created', 'request-revised') AND e.version IS NOT NULL
         ORDER BY e.seq LIMIT 1"
    );
    let (on, waiting) = (visible("w.on_request"), visible("w.request_id"));
    format!(
        "json_object('request', json_object('id', {r}.request_id, 'revision', {r}.revision),
             'version', {r}.version, 'work', {r}.work, 'conversation', {r}.conversation,
             'by', {r}.created_by, 'assignee', {r}.assignee_subject,
             'created', {r}.created, 'changed', {r}.changed,
             'deadline', (SELECT said ->> '$.deadline' FROM ({content})),
             'producer', ({producer}),
             'blocked', {r}.work = 'blocked' OR EXISTS (
                 SELECT 1 FROM coordination_dependency w WHERE w.scope_id = ?1
                     AND w.request_id = {r}.request_id AND w.revision = {r}.revision
                     AND NOT ({on} AND EXISTS (SELECT 1 FROM coordination_request q
                         WHERE q.scope_id = ?1 AND q.request_id = w.on_request
                             AND q.revision = w.on_revision AND q.work = 'resolved'))),
             'blocking', EXISTS (
                 SELECT 1 FROM coordination_dependency w JOIN coordination_request q
                     ON q.scope_id = w.scope_id AND q.request_id = w.request_id
                         AND q.revision = w.revision
                 WHERE w.scope_id = ?1 AND w.on_request = {r}.request_id
                     AND w.on_revision = {r}.revision AND q.work IN {NOT_CLOSED} AND {waiting}),
             'deliveries', json((SELECT json_group_array(json_object('recipient', d.recipient,
                     'repository', d.repository, 'state', d.state,
                     'mine', json(iif(d.repository IN {MY_REPOSITORIES}, 'true', 'false')), 'changed', d.changed,
                     'attempts', d.attempts, 'dead', json(iif(d.dead, 'true', 'false'))))
                 FROM (SELECT * FROM coordination_delivery
                     WHERE scope_id = ?1 AND request_id = {r}.request_id
                         AND revision = {r}.revision ORDER BY recipient) d
                 WHERE (SELECT everything FROM sees) OR d.repository IN {MY_REPOSITORIES})))"
    )
}

/// What one statement found.
struct Seen {
    epoch: String,
    head: u64,
    pruned: u64,
    view: String,
    /// Whether the caller holds a resolver's grant.
    resolves: bool,
    /// The consumer's own row, when it is of this epoch and view.
    has_cursor: bool,
    served: u64,
    confirmed: u64,
    /// The rows of the same subject and client, this one aside.
    others: u64,
    found: Option<String>,
}

impl Seen {
    fn position(&self, seq: u64) -> Position {
        Position {
            epoch: self.epoch.clone(),
            seq,
            view: self.view.clone(),
        }
    }

    fn confirmed(&self) -> Option<Position> {
        self.has_cursor.then(|| self.position(self.confirmed))
    }

    /// Whether everything after `from` is still there for this caller. One beyond
    /// the head is of another history, such as that before a restore.
    fn serves(&self, from: &Position) -> bool {
        from.epoch == self.epoch
            && from.view == self.view
            && (self.pruned..=self.head).contains(&from.seq)
    }

    const fn reset<T>(&self) -> Read<T> {
        Read::Reset {
            watermark: self.pruned,
        }
    }

    fn read<T: DeserializeOwned>(&self) -> Result<Option<T>, Error> {
        self.found.as_deref().map(read_json).transpose()
    }
}

/// One caller at one scope.
struct Desk<'a> {
    store: &'a StoreHandle,
    scope: ScopeId,
    by: &'a Sender,
    owns_scope: bool,
    consumer: &'a str,
}

impl<'a> Desk<'a> {
    fn new(
        store: &'a StoreHandle,
        scope: &Scope,
        by: &'a Sender,
        consumer: &'a str,
    ) -> Result<Self, Error> {
        project(scope)?;
        Ok(Self {
            store,
            scope: ScopeId::of(scope),
            by,
            owns_scope: by.presence == Presence::Person && by.subject == scope.owner,
            consumer,
        })
    }

    /// The first three parameters of every statement here.
    fn caller(&self) -> Vec<Value> {
        vec![
            Value::from(&self.scope),
            Value::from(self.by.subject.as_str()),
            Value::from(self.by.client.as_deref().unwrap_or_default()),
        ]
    }

    async fn write(&self, sql: &'static str, values: Vec<Value>) -> Result<u64, Error> {
        let done = self
            .store
            .txn(vec![Statement::with_params(sql, values)])
            .await?;
        Ok(done.first().map_or(0, |one| one.rows_affected))
    }

    /// Read the head, the grants, the consumer's row and what `found` selects, at
    /// one moment. `found` returns one column and at most one row; `c` is the
    /// consumer's row and `with` starts at `?6`.
    async fn look(&self, found: &str, with: Vec<Value>) -> Result<Result<Seen, Denial>, Error> {
        #[derive(Deserialize)]
        struct Row {
            epoch: String,
            head: i64,
            pruned: i64,
            grants: String,
            cursor_epoch: Option<String>,
            cursor_view: Option<String>,
            served: Option<i64>,
            confirmed: Option<i64>,
            others: i64,
            found: Option<String>,
        }
        let sql = format!(
            "WITH {MINE}
             SELECT h.epoch, h.seq AS head, h.pruned,
                 (SELECT json_group_array(json_array(role, repository)) FROM mine) AS grants,
                 c.epoch AS cursor_epoch, c.view AS cursor_view, c.served, c.confirmed,
                 (SELECT COUNT(*) FROM coordination_cursor n WHERE n.scope_id = ?1
                     AND n.subject = ?2 AND n.client = ?3 AND n.consumer <> ?5) AS others,
                 ({found}) AS found
             FROM coordination_head h LEFT JOIN coordination_cursor c
                 ON c.scope_id = h.scope_id AND c.subject = ?2 AND c.client = ?3
                     AND c.consumer = ?5
             WHERE h.scope_id = ?1"
        );
        let mut values = self.caller();
        values.extend([Value::from(self.owns_scope), Value::from(self.consumer)]);
        values.extend(with);
        let rows: Vec<Row> = ask(self.store, sql, values).await?;
        let Some(row) = rows.into_iter().next() else {
            return Ok(Err(Denial::NoGrant));
        };
        let grants: BTreeSet<(CoordinationRole, String)> = read_json(&row.grants)?;
        if grants.is_empty() && !self.owns_scope {
            return Ok(Err(Denial::NoGrant));
        }
        let mut view =
            hex_digest(&serde_json::to_vec(&(self.owns_scope, &grants)).map_err(|_| broken())?);
        view.truncate(VIEW_DIGITS);
        let has_cursor = row.cursor_epoch.as_ref() == Some(&row.epoch)
            && row.cursor_view.as_ref() == Some(&view);
        Ok(Ok(Seen {
            epoch: row.epoch,
            head: read_count(row.head)?,
            pruned: read_count(row.pruned)?,
            view,
            resolves: grants
                .iter()
                .any(|(role, _)| *role == CoordinationRole::Resolver),
            has_cursor,
            served: read_count(row.served.unwrap_or_default())?,
            confirmed: read_count(row.confirmed.unwrap_or_default())?,
            others: read_count(row.others)?,
            found: row.found,
        }))
    }

    /// Note how far the consumer was served. `false` when the scope was erased or
    /// another consumer came in since, and all has to be read again.
    async fn served(&self, seen: &Seen, to: &Position) -> Result<Result<bool, Denial>, Error> {
        if seen.has_cursor && to.seq <= seen.served {
            return Ok(Ok(true));
        }
        if seen.others >= u64::from(MAX_CONSUMERS) {
            return Ok(Err(Denial::Limit {
                what: "consumers of one client",
                most: u64::from(MAX_CONSUMERS),
            }));
        }
        let mut values = self.caller();
        values.extend([
            Value::from(self.consumer),
            Value::from(to.epoch.as_str()),
            Value::from(to.view.as_str()),
            Value::Integer(count(to.seq)?),
            Value::from(MAX_CONSUMERS),
        ]);
        // What was confirmed under other grants says nothing about what these show.
        let done = self
            .write(
                "INSERT INTO coordination_cursor
                     (scope_id, subject, client, consumer, epoch, view, served, confirmed)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, 0
                 WHERE EXISTS (SELECT 1 FROM coordination_head
                         WHERE scope_id = ?1 AND epoch = ?5)
                     AND (SELECT COUNT(*) FROM coordination_cursor WHERE scope_id = ?1
                         AND subject = ?2 AND client = ?3 AND consumer <> ?4) < ?8
                 ON CONFLICT (scope_id, subject, client, consumer) DO UPDATE SET
                     served = CASE WHEN coordination_cursor.epoch = excluded.epoch
                             AND coordination_cursor.view = excluded.view
                         THEN MAX(coordination_cursor.served, excluded.served)
                         ELSE excluded.served END,
                     confirmed = CASE WHEN coordination_cursor.epoch = excluded.epoch
                             AND coordination_cursor.view = excluded.view
                         THEN coordination_cursor.confirmed ELSE 0 END,
                     epoch = excluded.epoch, view = excluded.view",
                values,
            )
            .await?;
        Ok(Ok(done == 1))
    }
}

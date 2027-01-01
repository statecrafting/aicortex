//! What of the findings of a scope waits for somebody (spec 045 B-8, D-41).
//!
//! A conflict and evidence that changed are read from the findings alone. Neither is a
//! state that anybody sets, and neither is shown to everybody who may see it: it waits
//! for who has the request that it came with in the inbox, and a conflict also for a
//! resolver.

use aicortex_types::{RequestId, Scope};
use rahi_store::{StoreHandle, Value};
use rahi_types::Error;
use serde::Deserialize;

use crate::coordination_findings::{Known, Shown, Standing, about, by_thing, seen, shown};
use crate::coordination_read::{MY_REPOSITORIES, NOT_CLOSED, Read, look_at};
use crate::coordination_repo::{Sender, broken, read_json};

/// The most conflicts, and the most changes, that one answer names.
pub const MAX_ATTENTION: u32 = 20;

/// Evidence that came with a request and is no longer what is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    /// The request.
    pub request: RequestId,
    /// The last that came with it about this thing.
    pub was: Standing,
    /// What stands now, with another value.
    pub now: Known,
}

/// What waits for a caller, the latest report first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attention {
    /// At most [`MAX_ATTENTION`].
    pub conflicts: Vec<Known>,
    /// How many conflicts wait for the caller, those that are left out included.
    pub all_conflicts: u64,
    /// At most [`MAX_ATTENTION`].
    pub changed: Vec<Changed>,
    /// How many changes wait for the caller, those that are left out included.
    pub all_changed: u64,
}

#[derive(Deserialize)]
struct Was {
    request: RequestId,
    was: Shown,
}

#[derive(Deserialize)]
struct Found {
    all_conflicts: u64,
    conflicts: Vec<Shown>,
    all_changed: u64,
    changed: Vec<Was>,
    now: Vec<Shown>,
}

/// The conflicts and the changes that wait for a caller, all at one moment.
///
/// A request waits for a caller here as it does in the inbox: it is not closed, and it
/// is for one of the caller's repositories, or its work is reported and the caller is
/// a resolver.
///
/// # Errors
///
/// [`Error::Validation`] for a scope that is not a project; the store's error;
/// [`Error::Integrity`] for a row that does not read.
pub async fn attention(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
) -> Result<Read<Attention>, Error> {
    let resolves = "EXISTS (SELECT 1 FROM mine WHERE role = 'resolver')";
    let (one, sees_f, sees_g) = (shown(), seen("f"), seen("g"));
    let standing = |things: &str| {
        format!(
            "json((SELECT json_group_array({one}) FROM (
                 SELECT f.* FROM coordination_finding f INDEXED BY coordination_finding_stands
                 WHERE f.scope_id = ?1 AND f.stands = 1 AND {sees_f} AND f.about IN ({things})
                 ORDER BY f.seq, f.place) f))"
        )
    };
    let conflicts = standing("SELECT about FROM conflict ORDER BY last DESC LIMIT ?6");
    let now = standing("SELECT about FROM changed ORDER BY seq DESC, place LIMIT ?6");
    // Of one request only the last that it says about a thing counts, and only when
    // nothing of that request stands about it.
    // `CROSS` has SQLite go from the requests to their findings, which are few.
    let found = format!(
        "WITH waiting (request_id) AS (
             SELECT r.request_id FROM coordination_request r
             WHERE r.scope_id = ?1 AND r.work IN {NOT_CLOSED}
                 AND ((r.work = 'reported' AND {resolves}) OR EXISTS (
                     SELECT 1 FROM coordination_delivery d
                     WHERE d.scope_id = ?1 AND d.request_id = r.request_id
                         AND d.revision = r.revision AND d.repository IN {MY_REPOSITORIES}))),
         conflict (about, last) AS (
             SELECT f.about, MAX(f.seq) FROM coordination_finding f
             WHERE f.scope_id = ?1 AND f.stands = 1 AND {sees_f}
             GROUP BY f.about HAVING COUNT(*) > 1 AND ({resolves}
                 OR SUM(f.request_id IN (SELECT request_id FROM waiting)) > 0)),
         changed AS (
             SELECT f.* FROM waiting w CROSS JOIN coordination_finding f
                 ON f.scope_id = ?1 AND f.request_id = w.request_id
             WHERE f.stands = 0 AND f.withdrawn IS NULL
                 AND NOT EXISTS (SELECT 1 FROM coordination_finding n
                     WHERE n.scope_id = ?1 AND n.about = f.about
                         AND n.request_id = f.request_id AND n.withdrawn IS NULL
                         AND (n.stands = 1
                             OR (n.observed, n.seq, n.place) > (f.observed, f.seq, f.place)))
                 AND EXISTS (SELECT 1 FROM coordination_finding g
                     WHERE g.scope_id = ?1 AND g.about = f.about AND g.stands = 1 AND {sees_g})
                 AND NOT EXISTS (SELECT 1 FROM coordination_finding g
                     WHERE g.scope_id = ?1 AND g.about = f.about AND g.stands = 1
                         AND g.value = f.value AND {sees_g}))
         SELECT json_object(
             'all_conflicts', (SELECT COUNT(*) FROM conflict),
             'conflicts', {conflicts},
             'all_changed', (SELECT COUNT(*) FROM changed),
             'changed', json((SELECT json_group_array(
                     json_object('request', f.request_id, 'was', {one}))
                 FROM (SELECT * FROM changed ORDER BY seq DESC, place LIMIT ?6) f)),
             'now', {now})"
    );
    let with = vec![Value::from(MAX_ATTENTION)];
    let found: Found = match look_at(store, scope, by, &found, with).await? {
        Ok(found) => read_json(&found.ok_or_else(broken)?)?,
        Err(denial) => return Ok(Read::Refused(denial)),
    };
    let read = |all: Vec<Shown>| {
        let all: Vec<_> = all
            .into_iter()
            .map(Shown::standing)
            .collect::<Result<_, _>>()?;
        by_thing(all)
    };
    let mut conflicts: Vec<Known> = read(found.conflicts)?.into_values().collect();
    let last = |known: &Known| known.findings.iter().map(|one| one.report).max();
    conflicts.sort_by_key(|known| core::cmp::Reverse(last(known)));
    let now = read(found.now)?;
    let mut changed = Vec::new();
    for one in found.changed {
        let was = one.was.standing()?;
        let now = now.get(&about(&was.finding)?).cloned();
        changed.push(Changed {
            request: one.request,
            now: now.ok_or_else(broken)?,
            was,
        });
    }
    Ok(Read::Found(Attention {
        conflicts,
        all_conflicts: found.all_conflicts,
        changed,
        all_changed: found.all_changed,
    }))
}

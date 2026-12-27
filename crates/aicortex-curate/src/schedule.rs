//! The schedule (spec 034 B-1, D-40): when the curation workers run, and what
//! the scope's owner hears of it.

use std::collections::{BTreeMap, BTreeSet};

use aicortex_api::events::{ApiEvent, EventData, Events, RunCounts, scope_label};
use aicortex_store::curation_runs::{CurationRun, CurationState};
use aicortex_store::{CurationRepo, ScopeId, ScopeRepo};
use aicortex_types::Scope;
use rahi_store::StoreHandle;
use rahi_types::{Error, UnixSeconds};

use crate::worker::Pass;

/// How many scopes are listed at a time.
const SCOPE_PAGE: u32 = 100;

/// How long a pass that ran out of budget rests: an hour. Each attempt records
/// a run, and the owner may raise the budget before the period ends.
pub const EXHAUSTED_REST_SECS: u64 = 3_600;

/// One pass over a scope. The expiry and the enrichment worker have two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Job {
    Atomize,
    Consolidate,
    Enrich,
    Expire,
    Stale,
    Edges,
    Digest,
}

impl Job {
    /// In this order the parts of a split memory are compared, the edges of what
    /// was just retired are looked at, and the digest tells what was done.
    const ALL: [Self; 7] = [
        Self::Atomize,
        Self::Consolidate,
        Self::Enrich,
        Self::Expire,
        Self::Stale,
        Self::Edges,
        Self::Digest,
    ];

    async fn run(
        self,
        store: &StoreHandle,
        scope: &Scope,
        now: UnixSeconds,
    ) -> Result<Pass, Error> {
        match self {
            Self::Atomize => crate::atomize::atomize(store, scope, now).await,
            Self::Consolidate => crate::consolidate::consolidate(store, scope, now).await,
            Self::Enrich => crate::enrich::enrich(store, scope, now).await,
            Self::Expire => crate::expire::expire(store, scope, now).await,
            Self::Stale => crate::stale::flag_stale(store, scope, now).await,
            Self::Edges => crate::edges::retire_edges(store, scope, now).await,
            Self::Digest => crate::digest::digest(store, scope, now).await,
        }
    }
}

/// What one round over every scope came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Round {
    /// Runs that ended.
    pub ran: u32,
    /// Passes that failed, and scopes that could not be read.
    pub failed: u32,
    /// Whether a run left work that can be done now.
    pub more: bool,
}

/// Runs the workers of every scope that enabled one.
#[derive(Debug)]
pub struct Scheduler {
    events: Events,
    /// Until when a pass rests in a scope.
    rest: BTreeMap<(String, Job), UnixSeconds>,
    /// The held plan of each pass whose owner was told.
    told: BTreeMap<(String, Job), String>,
}

impl Scheduler {
    /// A schedule that reports on `events`.
    #[must_use]
    pub fn new(events: Events) -> Self {
        Self {
            events,
            rest: BTreeMap::new(),
            told: BTreeMap::new(),
        }
    }

    /// Give every worker of every scope one bounded pass. One that fails is
    /// counted, and the others still get theirs.
    ///
    /// # Errors
    ///
    /// The store's, when the scopes cannot be listed.
    pub async fn round(
        &mut self,
        store: &StoreHandle,
        clock: impl Fn() -> UnixSeconds,
    ) -> Result<Round, Error> {
        let start = clock();
        self.rest.retain(|_, until| *until > start);
        let mut round = Round::default();
        let mut listed = BTreeSet::new();
        let mut after = String::new();
        loop {
            let page = CurationRepo::enabled_scopes(store, &after, SCOPE_PAGE).await?;
            let Some(last) = page.last() else { break };
            after.clone_from(last);
            for id in page {
                match ScopeRepo::by_id(store, &id).await {
                    Ok(Some(row)) => {
                        self.scope(store, &id, &row.scope, &clock, &mut round).await;
                    }
                    // It was erased since it was listed.
                    Ok(None) => {}
                    Err(_) => round.failed = round.failed.saturating_add(1),
                }
                listed.insert(id);
            }
        }
        self.told.retain(|(id, _), _| listed.contains(id));
        Ok(round)
    }

    /// Give every worker that `scope` enabled one bounded pass now, whether or
    /// not one rests (043 B-3).
    pub async fn once(
        events: Events,
        store: &StoreHandle,
        scope: &Scope,
        clock: impl Fn() -> UnixSeconds,
    ) -> Round {
        let mut round = Round::default();
        let id = ScopeId::of(scope);
        Self::new(events)
            .scope(store, id.as_str(), scope, &clock, &mut round)
            .await;
        round
    }

    async fn scope(
        &mut self,
        store: &StoreHandle,
        id: &str,
        scope: &Scope,
        clock: &impl Fn() -> UnixSeconds,
        round: &mut Round,
    ) {
        for job in Job::ALL {
            let key = (id.to_owned(), job);
            if self.rest.contains_key(&key) {
                continue;
            }
            let now = clock();
            match job.run(store, scope, now).await {
                Ok(Pass::Off | Pass::Idle) => {
                    self.told.remove(&key);
                }
                // The pass finds its plan again until the owner answers. One
                // that fails or rests in between leaves what was told as it is.
                Ok(Pass::Waiting { plan }) => {
                    if self.told.insert(key, plan.clone()).as_ref() != Some(&plan) {
                        self.publish(scope, plan, CurationState::Held, None);
                    }
                }
                Ok(Pass::Ran { run, more }) => {
                    self.told.remove(&key);
                    round.ran = round.ran.saturating_add(1);
                    round.more |= more;
                    if run.state == CurationState::Exhausted {
                        let until = now.get().saturating_add(EXHAUSTED_REST_SECS);
                        self.rest.insert(key, UnixSeconds::new(until));
                    }
                    let CurationRun {
                        id,
                        state,
                        created,
                        retired,
                        ..
                    } = *run;
                    self.publish(scope, id, state, Some(RunCounts { created, retired }));
                }
                Err(_) => round.failed = round.failed.saturating_add(1),
            }
        }
    }

    fn publish(&self, scope: &Scope, id: String, state: CurationState, counts: Option<RunCounts>) {
        self.events.publish(ApiEvent {
            owner: scope.owner.clone(),
            name: "curation",
            data: EventData {
                scope: scope_label(scope),
                id: Some(id),
                state: state.label().to_owned(),
                reason_code: None,
                counts,
            },
        });
    }
}

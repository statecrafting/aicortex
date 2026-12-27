//! Explicit signed capture, never ambient subscriptions (032 B-1 to B-8).

pub mod binding;
pub mod browser;
pub mod chat;
pub mod verify;

use aicortex_api::{Api, ApiRoute, verdicts};
use aicortex_gate::{
    Candidate, DigestRef, KIND_QUARANTINE, KIND_REFUSE, Origin, Verdict, ledger_entry,
};
use aicortex_store::webhook_tables::Binding;
use aicortex_store::{
    Captured, DIGEST_ALGORITHM, DecisionKey, DecisionKeyRepo, DecisionOutbox, DecisionRefRepo,
    Lifecycle, RefKind, WebhookRepo,
};
use aicortex_types::{
    Actor, ActorId, Importance, MemoryBody, MemoryId, MemoryKind, MemoryParts, Provenance, Scope,
    SourceRef, SourceSystem, TrustClass,
};
use axum::{
    Json,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{MethodRouter, post},
};
use rahi_kernel::{CapabilityKind, Governed, Secrets};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Envelope, TxnBuilder};
use rahi_types::{Error, Revision, Sub, UnixSeconds};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Manifest resource containing the Slack signing secret (032 D-3).
pub const SLACK_SECRET: &str = "slack-signing-secret";

/// Shared limits and secret source, accessed only through the kernel facade (032 B-1).
#[derive(Clone)]
pub struct Webhooks {
    secrets: Secrets,
    // No scope exists before the first link. Keep these bounded process metrics
    // until a verified link supplies an owner; only then persist scoped rows (032 B-2).
    pending: Arc<Mutex<BTreeMap<(String, String), u32>>>,
    /// Content-free verification metrics (032 B-1).
    pub budget: verify::Budget,
    clock: Arc<dyn Fn() -> UnixSeconds + Send + Sync>,
}

impl Webhooks {
    /// Compose the routes over the operator's secret source (032 D-3).
    #[must_use]
    pub fn new(secrets: Secrets) -> Self {
        Self {
            secrets,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            budget: verify::Budget::default(),
            clock: Arc::new(aicortex_api::capture::now),
        }
    }

    /// Supply the same trusted clock to signatures, code expiry and budgets (032 B-1).
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> UnixSeconds + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// Authenticated linking and clip routes (032 B-2, B-5).
    #[must_use]
    pub fn routes(&self) -> Vec<ApiRoute> {
        binding::routes(self.clone())
    }

    /// Signature-only methods for the API's restricted webhook seam (032 B-1).
    pub fn signed_routes(&self) -> (MethodRouter<Api>, MethodRouter<Api>) {
        let slack = self.clone();
        let browser = self.clone();
        (
            post(move |State(api): State<Api>, request: Request| {
                let slack = slack.clone();
                async move { chat::receive(&slack, &api, request).await.into_response() }
            }),
            post(move |State(api): State<Api>, request: Request| {
                let browser = browser.clone();
                async move {
                    browser::signed(&browser, &api, request)
                        .await
                        .into_response()
                }
            }),
        )
    }

    async fn count_pending(&self, team: &str, user: &str) -> Result<(), Failure> {
        let mut pending = self.pending.lock().await;
        let identity = (team.to_owned(), user.to_owned());
        if pending.len() >= 4096 && !pending.contains_key(&identity) {
            return Err(Failure(StatusCode::TOO_MANY_REQUESTS));
        }
        let count = pending.entry(identity).or_default();
        *count = count.saturating_add(1);
        Ok(())
    }

    async fn attach_pending(&self, api: &Api, team: &str, user: &str) -> Result<(), Failure> {
        let Some(binding) = WebhookRepo::identity(api.app.store(), team, user).await? else {
            return Err(malformed());
        };
        let mut pending = self.pending.lock().await;
        let attempts: Vec<_> = pending
            .iter()
            .filter(|((workspace, _), _)| workspace == team)
            .map(|((_, user), count)| (user.clone(), *count))
            .collect();
        if !attempts.is_empty() {
            WebhookRepo::attach_attempts(api.app.store(), &binding, &attempts).await?;
            pending.retain(|(workspace, _), _| workspace != team);
        }
        Ok(())
    }

    fn now(&self) -> UnixSeconds {
        (self.clock)()
    }

    async fn slack_key(&self, api: &Api) -> Result<String, Failure> {
        let facade = Governed::new(
            api.app.kernel(),
            "webhooks",
            CapabilityKind::SecretRead,
            SLACK_SECRET,
            self.secrets.clone(),
        )?;
        Ok(facade.read(&Sub::new("aicortex-webhooks")).await?)
    }
}

/// Content-free acknowledgements, including failures (032 B-6, FR-005).
#[derive(Serialize)]
pub struct Ack {
    id: Option<MemoryId>,
    state: &'static str,
}
impl Ack {
    fn state(state: &'static str) -> Self {
        Self { id: None, state }
    }
}
impl IntoResponse for Ack {
    fn into_response(self) -> Response {
        Json(self).into_response()
    }
}

pub(super) struct Failure(StatusCode);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(Ack::state("refused"))).into_response()
    }
}
impl From<Error> for Failure {
    fn from(_: Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR)
    }
}
fn malformed() -> Failure {
    Failure(StatusCode::BAD_REQUEST)
}

struct Capture {
    scope: Scope,
    text: String,
    source: SourceRef,
    actor: String,
    own: bool,
    captured: UnixSeconds,
}

async fn capture(
    api: &Api,
    input: Capture,
    binding: Option<&Binding>,
    at: UnixSeconds,
) -> Result<Ack, Failure> {
    let parts = MemoryParts {
        id: MemoryId::now_v7(),
        scope: input.scope,
        kind: MemoryKind::Observation,
        // 032 D-6: outside titles and media must never enter a merged body.
        body: MemoryBody::text(input.text),
        actor: Actor::human(ActorId::new(input.actor).map_err(|_| malformed())?),
        provenance: Provenance::captured(input.source, input.captured, at),
        trust: TrustClass::Assertion,
        importance: Importance::at(at).map_err(|_| malformed())?,
        created: at,
    };
    let candidate = Candidate::new(
        parts,
        if input.own {
            Origin::RegisteredAdapter
        } else {
            Origin::Asserted
        },
    );
    let verdict = api.gate.evaluate(&candidate);
    verdicts::count(&verdict);
    let scope = &candidate.parts.scope;
    let mut txn = TxnBuilder::new();
    if let Some(binding) = binding {
        WebhookRepo::guard(&mut txn, binding);
    }
    let captured = if let Some(admitted) = verdict.admitted() {
        let envelope = Envelope::new(
            "memory",
            Some(scope.owner.as_str().to_owned()),
            admitted.memory().id.to_string(),
            Revision::new(1),
        );
        Some(
            Lifecycle::new()
                .capture(api.app.store(), &mut txn, admitted, &envelope)
                .await?,
        )
    } else {
        None
    };
    let stored = captured.map(Captured::id);
    let merged = captured.is_some_and(Captured::is_merge);
    // 032 D-6: a merge creates no quarantine row or quarantine decision.
    if let Some(reason) = verdict.reason().filter(|_| !merged) {
        let key = DecisionKey::mint()?;
        let digest = DigestRef {
            digest: key.digest(&api.gate.digest_material(&candidate)),
            algorithm: DIGEST_ALGORITHM.into(),
            key_id: key.id().to_string(),
        };
        DecisionKeyRepo::stage(&mut txn, scope, &key, stored, at);
        let kind = if matches!(verdict, Verdict::Refuse(_)) {
            KIND_REFUSE
        } else {
            KIND_QUARANTINE
        };
        let entry = ledger_entry(kind, reason, scope, &scope.owner, &digest, stored);
        let id = format!("{kind}-{}", candidate.parts.id);
        if let Some(memory) = stored {
            DecisionRefRepo::stage(&mut txn, scope, memory, &id, RefKind::Quarantine, at);
        }
        let decision = Decision::new(
            DecisionId::new(&id),
            DecisionKind::new(kind),
            entry.actor,
            if entry.denied {
                Outcome::Deny
            } else {
                Outcome::Allow
            },
            entry.reason,
        )
        .with_payload(entry.payload);
        txn.push(DecisionOutbox::stage(scope, &decision, at)?);
    }
    api.app.store().txn(txn.into_statements()).await?;
    Ok(Ack {
        id: stored,
        state: match verdict {
            _ if merged => "merged",
            Verdict::Admit(_) => "admitted",
            Verdict::Quarantine(..) => "quarantined",
            Verdict::Refuse(_) => "refused",
        },
    })
}

fn source(system: &str, external: serde_json::Value) -> Result<SourceRef, Failure> {
    Ok(
        SourceRef::new(SourceSystem::new(system).map_err(|_| malformed())?)
            .with_external_id(external.to_string()),
    )
}

//! Closed-schema clips over OAuth or a binding-specific signature (032 B-5, D-2).

use super::{Ack, Capture, Failure, Webhooks, capture, malformed, source, verify};
use aicortex_api::{Api, Caller};
use aicortex_store::{WebhookRepo, webhook_tables::Binding};
use aicortex_types::Scope;
use axum::{extract::Request, http::StatusCode};
use rahi_types::UnixSeconds;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clip {
    selection: String,
    url: String,
    title: String,
    captured_at: u64,
}

pub(super) async fn signed(
    webhooks: &Webhooks,
    api: &Api,
    request: Request,
) -> Result<Ack, Failure> {
    // The fallback binding is in a header; its budget precedes body reads (D-5).
    if verify::header(request.headers(), "content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > verify::MAX_BYTES)
    {
        return Err(Failure(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let now = webhooks.now();
    webhooks
        .budget
        .take("browser:endpoint".into(), 600, now.get())?;
    let id = verify::header(request.headers(), "x-aicortex-binding")
        .ok_or_else(|| webhooks.budget.invalid())?;
    if id.len() > 128 {
        return Err(webhooks.budget.invalid());
    }
    webhooks
        .budget
        .take(format!("browser:{id}"), 30, now.get())?;
    let binding = WebhookRepo::browser(api.app.store(), id)
        .await?
        .ok_or_else(|| webhooks.budget.invalid())?;
    let key = WebhookRepo::key(api.app.store(), &binding)
        .await?
        .ok_or_else(|| webhooks.budget.invalid())?;
    let (headers, bytes) = verify::raw(request).await?;
    if !verify::signature(&headers, &bytes, &key, true, now.get()) {
        return Err(webhooks.budget.invalid());
    }
    clip(api, &bytes, binding.scope.clone(), Some(&binding), now).await
}

pub(super) async fn oauth(
    webhooks: &Webhooks,
    api: &Api,
    caller: &Caller,
    request: Request,
) -> Result<Ack, Failure> {
    let (_, bytes) = verify::raw(request).await?;
    let now = webhooks.now();
    webhooks
        .budget
        .take(format!("clip:{}", caller.sub().as_str()), 30, now.get())?;
    clip(
        api,
        &bytes,
        Scope::personal(caller.sub().clone()),
        None,
        now,
    )
    .await
}

async fn clip(
    api: &Api,
    bytes: &[u8],
    scope: Scope,
    binding: Option<&Binding>,
    now: UnixSeconds,
) -> Result<Ack, Failure> {
    let clip: Clip = serde_json::from_slice(bytes).map_err(|_| malformed())?;
    let source = source(
        "browser",
        serde_json::json!({"title":clip.title,"kind":"public"}),
    )?
    .with_locator(clip.url);
    let actor = scope.owner.as_str().to_owned();
    capture(
        api,
        Capture {
            scope,
            text: clip.selection,
            source,
            actor,
            own: false,
            captured: UnixSeconds::new(clip.captured_at),
        },
        binding,
        now,
    )
    .await
}

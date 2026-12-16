//! Interactive linking and scoped binding management (032 B-2, D-2, D-4).

use super::{Ack, Failure, Webhooks, browser, malformed, verify};
use aicortex_api::{
    Api, ApiRoute, ApiScope, Caller,
    dto::{ScopeQuery, ScopeRef},
};
use aicortex_store::WebhookRepo;
use axum::{
    Json,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{delete, get, post},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkRequest {
    platform: String,
    scope: Option<ScopeRef>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyRequest {
    scope: Option<ScopeRef>,
}

pub(super) fn routes(webhooks: Webhooks) -> Vec<ApiRoute> {
    let links = webhooks.clone();
    let keys = webhooks.clone();
    vec![
        ApiRoute::new(
            "/webhooks/links",
            ApiScope::MemoryWrite,
            post(
                move |State(api): State<Api>, caller: Caller, request: Request| {
                    let webhooks = links.clone();
                    async move {
                        let result: Result<_, Failure> = async {
                            interactive(&caller)?;
                            let (_, bytes) = verify::raw(request).await?;
                            let input: LinkRequest =
                                serde_json::from_slice(&bytes).map_err(|_| malformed())?;
                            if input.platform != "slack" {
                                return Err(malformed());
                            }
                            let scope = input
                                .scope
                                .unwrap_or_else(ScopeRef::personal)
                                .resolve(caller.sub())
                                .map_err(|_| malformed())?;
                            let code =
                                WebhookRepo::link_code(api.app.store(), &scope, webhooks.now())
                                    .await?;
                            Ok(Json(serde_json::json!({"code":code,"expires_in":600})))
                        }
                        .await;
                        result.into_response()
                    }
                },
            ),
        ),
        ApiRoute::new(
            "/webhooks/browser/keys",
            ApiScope::MemoryWrite,
            post(
                move |State(api): State<Api>, caller: Caller, request: Request| {
                    let webhooks = keys.clone();
                    async move {
                        let result: Result<_, Failure> = async {
                            interactive(&caller)?;
                            let (_, bytes) = verify::raw(request).await?;
                            let input: KeyRequest =
                                serde_json::from_slice(&bytes).map_err(|_| malformed())?;
                            let scope = input
                                .scope
                                .unwrap_or_else(ScopeRef::personal)
                                .resolve(caller.sub())
                                .map_err(|_| malformed())?;
                            let (binding, key) =
                                WebhookRepo::browser_key(api.app.store(), &scope, webhooks.now())
                                    .await?;
                            Ok(Json(serde_json::json!({"binding":binding.id,"key":key})))
                        }
                        .await;
                        result.into_response()
                    }
                },
            ),
        ),
        ApiRoute::new("/webhooks/bindings", ApiScope::MemoryRead, get(list)),
        ApiRoute::new(
            "/webhooks/bindings/{id}",
            ApiScope::MemoryWrite,
            delete(remove),
        ),
        ApiRoute::new(
            "/clips",
            ApiScope::MemoryWrite,
            post(
                move |State(api): State<Api>, caller: Caller, request: Request| {
                    let webhooks = webhooks.clone();
                    async move {
                        browser::oauth(&webhooks, &api, &caller, request)
                            .await
                            .into_response()
                    }
                },
            ),
        ),
    ]
}

fn interactive(caller: &Caller) -> Result<(), Failure> {
    if caller.is_service() {
        Err(Failure(StatusCode::FORBIDDEN))
    } else {
        Ok(())
    }
}

async fn list(
    State(api): State<Api>,
    caller: Caller,
    Query(query): Query<ScopeQuery>,
) -> Result<impl IntoResponse, Failure> {
    let scope = query
        .scope_ref()
        .resolve(caller.sub())
        .map_err(|_| malformed())?;
    let bindings = WebhookRepo::list(api.app.store(), &scope).await?;
    let attempts = WebhookRepo::attempts(api.app.store(), &scope).await?;
    Ok(Json(
        serde_json::json!({"bindings":bindings,"attempts":attempts}),
    ))
}

async fn remove(
    State(api): State<Api>,
    caller: Caller,
    Path(id): Path<String>,
    Query(query): Query<ScopeQuery>,
) -> Result<Ack, Failure> {
    let scope = query
        .scope_ref()
        .resolve(caller.sub())
        .map_err(|_| malformed())?;
    WebhookRepo::delete(api.app.store(), &scope, &id).await?;
    Ok(Ack::state("unbound"))
}

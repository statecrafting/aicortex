//! Source credentials over HTTP (spec 065 B-4): a person stores, lists and
//! deletes the secrets of their own scope, and no answer ever holds one.
//!
//! A label is what people tell their accounts apart by, so it never appears in
//! a request path: it travels in a body, and a deletion names the credential's
//! opaque id. A refusal of a body does not quote it.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use aicortex_store::{
    CredentialAccount, CredentialInfo, CredentialLabel, CredentialRepo, SealingKey, SourceSecret,
};
use aicortex_types::{Scope, SourceSystem};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, put};
use rahi_edge::AppState;
use rahi_types::Error;
use serde::{Deserialize, Serialize};

use crate::capture::now;
use crate::dto::ScopeRef;
use crate::{Api, ApiError, ApiResult, ApiRoute, ApiScope, Caller};

/// The path that lists a scope's credentials, under the API prefix.
pub const PATH: &str = "/scopes/{id}/credentials";

/// The path of one: a `PUT` names the source, a `DELETE` the credential's id.
pub const ONE_PATH: &str = "/scopes/{id}/credentials/{name}";

/// The most bytes a request may carry: the longest secret, with every byte
/// escaped, and a label.
const MAX_REQUEST_BYTES: usize = 32 * 1024;

/// Why there is no key to seal under.
#[derive(Debug)]
pub enum KeyError {
    /// The deployment set none (B-3).
    Absent,
    /// The deployment set a value that is not a key (065 D-17).
    Malformed,
    /// It could not be read.
    Failed(Error),
}

impl From<KeyError> for ApiError {
    fn from(error: KeyError) -> Self {
        let unavailable = |code, detail: &str| {
            Self::new(StatusCode::SERVICE_UNAVAILABLE, code, detail.to_owned())
        };
        match error {
            KeyError::Absent => unavailable(
                "credentials_unavailable",
                "this deployment holds no key for source credentials",
            ),
            KeyError::Malformed => unavailable(
                "credential_key_malformed",
                "this deployment's key for source credentials is not a key",
            ),
            KeyError::Failed(error) => error.into(),
        }
    }
}

/// Reads the key a request seals under. The app supplies it, because only the
/// app may read the deployment's secrets (B-3).
pub type KeyReader = Arc<
    dyn Fn(AppState) -> Pin<Box<dyn Future<Output = Result<SealingKey, KeyError>> + Send>>
        + Send
        + Sync,
>;

/// The routes, for the app to hand to `Api::with_routes`. `sources` are the
/// registered adapters, the only ones a credential can be for (B-1).
#[must_use]
pub fn routes(key: KeyReader, sources: BTreeSet<String>) -> Vec<ApiRoute> {
    let sources = Arc::new(sources);
    let on_list = {
        let key = Arc::clone(&key);
        move |State(api): State<Api>, caller: Caller, Path(id): Path<String>| {
            let key = Arc::clone(&key);
            async move { list(&api, &caller, &id, &key).await }
        }
    };
    let on_put = {
        let key = Arc::clone(&key);
        move |State(api): State<Api>,
              caller: Caller,
              Path((id, source)): Path<(String, String)>,
              body: Bytes| {
            let (key, sources) = (Arc::clone(&key), Arc::clone(&sources));
            async move {
                let (scope, key) = admit(&api, &caller, &id, &key).await?;
                if !sources.contains(&source) {
                    return Err(ApiError::not_found());
                }
                store(&api, &caller, &scope, &source, &body, &key).await
            }
        }
    };
    let on_delete = move |State(api): State<Api>,
                          caller: Caller,
                          Path((id, credential)): Path<(String, String)>| {
        let key = Arc::clone(&key);
        async move { remove(&api, &caller, &id, &credential, &key).await }
    };
    vec![
        ApiRoute::new(PATH, ApiScope::MemoryWrite, get(on_list)),
        ApiRoute::new(ONE_PATH, ApiScope::MemoryWrite, put(on_put)),
        ApiRoute::new(ONE_PATH, ApiScope::MemoryWrite, delete(on_delete)),
    ]
}

/// No `Debug`: it holds the secret.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutBody {
    label: String,
    secret: String,
}

/// What a `PUT` answers.
#[derive(Debug, Serialize)]
struct Written {
    credential_id: String,
    replaced: bool,
}

/// One credential of a listing, and all it says of it (B-4).
#[derive(Debug, Serialize)]
struct Listed {
    credential_id: String,
    source_id: String,
    label: String,
    key_id: String,
    created: u64,
    rotated: Option<u64>,
}

impl From<CredentialInfo> for Listed {
    fn from(info: CredentialInfo) -> Self {
        Self {
            credential_id: info.id,
            source_id: info.source.as_str().to_owned(),
            label: info.label.as_str().to_owned(),
            key_id: info.key_id,
            created: info.created.get(),
            rotated: info.rotated.map(|at| at.get()),
        }
    }
}

#[derive(Debug, Serialize)]
struct Listing {
    credentials: Vec<Listed>,
}

/// What every credential route asks first: a person, their own scope, and a
/// key (B-3, B-4, FR-006, FR-007).
async fn admit(
    api: &Api,
    caller: &Caller,
    id: &str,
    key: &KeyReader,
) -> ApiResult<(Scope, SealingKey)> {
    if caller.is_service() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "interactive_principal_required",
            "source credentials need a person's token; a client credentials token never \
             reaches them",
        ));
    }
    let scope = ScopeRef::in_path(id, caller.sub())?;
    let key = key(api.app.clone()).await?;
    Ok((scope, key))
}

async fn list(api: &Api, caller: &Caller, id: &str, key: &KeyReader) -> ApiResult<Json<Listing>> {
    let (scope, _) = admit(api, caller, id, key).await?;
    let held = CredentialRepo::list(api.app.store(), &scope).await?;
    Ok(Json(Listing {
        credentials: held.into_iter().map(Listed::from).collect(),
    }))
}

async fn store(
    api: &Api,
    caller: &Caller,
    scope: &Scope,
    source: &str,
    body: &Bytes,
    key: &SealingKey,
) -> ApiResult<(StatusCode, Json<Written>)> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            format!("a credential request is at most {MAX_REQUEST_BYTES} bytes"),
        ));
    }
    // The parser's own message can quote what it read.
    let body: PutBody = serde_json::from_slice(body)
        .map_err(|_| ApiError::invalid("the body is an object with a label and a secret"))?;
    let secret = SourceSecret::new(body.secret.into_bytes())?;
    let label = CredentialLabel::new(body.label)?;
    let source = SourceSystem::new(source).map_err(|_| ApiError::not_found())?;
    let account = CredentialAccount {
        scope,
        source: &source,
        label: &label,
    };
    let written =
        CredentialRepo::put(api.app.store(), &account, &secret, key, caller.sub(), now()).await?;
    let status = if written.replaced {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    let answer = Written {
        credential_id: written.id,
        replaced: written.replaced,
    };
    Ok((status, Json(answer)))
}

async fn remove(
    api: &Api,
    caller: &Caller,
    id: &str,
    credential: &str,
    key: &KeyReader,
) -> ApiResult<StatusCode> {
    let (scope, _) = admit(api, caller, id, key).await?;
    if CredentialRepo::delete(api.app.store(), &scope, credential, caller.sub(), now()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

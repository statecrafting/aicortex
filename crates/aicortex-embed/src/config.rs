//! Provider configuration, resolved once at boot (spec 015 B-4, B-5, B-6).
//!
//! The configuration is read from the process environment through rahi's
//! [`EnvReader`], so a test supplies a map. Nothing here opens a socket:
//! [`EmbeddingConfig::check_ceiling`] answers from the manifest alone, which
//! is what lets a deployment check it before it serves and what a chassis
//! preflight extension can call unchanged.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `AICORTEX_EMBED_PROVIDER` | `local` (default), `remote`, or `off` |
//! | `AICORTEX_EMBED_MODEL` | the model identity; absent means no provider |
//! | `AICORTEX_EMBED_DIMS` | vector width, required |
//! | `AICORTEX_EMBED_NORMALIZED` | `true` (default) or `false` |
//! | `AICORTEX_EMBED_MODELS_DIR` | the `models/` directory, default `models` |
//! | `AICORTEX_EMBED_WEIGHTS_FILE`, `_URL`, `_SHA256` | the pinned weights |
//! | `AICORTEX_EMBED_TOKENIZER_FILE`, `_URL`, `_SHA256` | the pinned tokenizer |
//! | `AICORTEX_EMBED_MAX_TOKENS` | token budget per text, default 512 |
//! | `AICORTEX_EMBED_ENDPOINT` | the remote `https` endpoint |
//! | `AICORTEX_EMBED_BYTES_PER_TOKEN` | the fewest bytes a token of the remote provider stands for |
//! | `AICORTEX_EMBED_PRICE_MICROS_PER_MILLION_TOKENS` | the remote price, in micro-units |
//! | `AICORTEX_EMBED_PRICE_CURRENCY` | the price's currency, required with a price |
//! | `AICORTEX_EMBED_MAX_PRICE_MICROS_PER_MILLION_TOKENS` | the most the remote provider charges |
//! | `AICORTEX_EMBED_REQUEST_OVERHEAD_TOKENS` | tokens each remote request adds to its texts |

use std::fmt;
use std::num::NonZeroU32;
use std::path::PathBuf;

use rahi_kernel::{CapabilityKind, Egress, Governed, Manifest, ServiceName};
use rahi_types::{EnvReader, Error, Sub};

use crate::local::{LocalProvider, WeightArtifact};
use crate::provider::{EmbeddingProvider, ModelId, Vector};
use crate::remote::{EmbeddingTransport, RemoteProvider, parse_https_endpoint, redacted_endpoint};
use crate::spend::{BatchPrice, Billing, Embedded};
use crate::static_model::{DEFAULT_MAX_TOKENS, StaticEmbeddingEngine};

/// The manifest service that holds the embedding pipeline's egress grants.
pub const EMBEDDING_SERVICE: &str = "embedding";

/// Provider selection.
pub const ENV_PROVIDER: &str = "AICORTEX_EMBED_PROVIDER";
/// Model identity.
pub const ENV_MODEL: &str = "AICORTEX_EMBED_MODEL";
/// Vector width.
pub const ENV_DIMS: &str = "AICORTEX_EMBED_DIMS";
/// Whether the provider returns L2-normalized vectors.
pub const ENV_NORMALIZED: &str = "AICORTEX_EMBED_NORMALIZED";
/// The directory holding model artifacts.
pub const ENV_MODELS_DIR: &str = "AICORTEX_EMBED_MODELS_DIR";
/// Weights file name beneath the models directory.
pub const ENV_WEIGHTS_FILE: &str = "AICORTEX_EMBED_WEIGHTS_FILE";
/// Weights fetch URL.
pub const ENV_WEIGHTS_URL: &str = "AICORTEX_EMBED_WEIGHTS_URL";
/// Weights SHA-256 pin.
pub const ENV_WEIGHTS_SHA256: &str = "AICORTEX_EMBED_WEIGHTS_SHA256";
/// Tokenizer file name beneath the models directory.
pub const ENV_TOKENIZER_FILE: &str = "AICORTEX_EMBED_TOKENIZER_FILE";
/// Tokenizer fetch URL.
pub const ENV_TOKENIZER_URL: &str = "AICORTEX_EMBED_TOKENIZER_URL";
/// Tokenizer SHA-256 pin.
pub const ENV_TOKENIZER_SHA256: &str = "AICORTEX_EMBED_TOKENIZER_SHA256";
/// Token budget per text.
pub const ENV_MAX_TOKENS: &str = "AICORTEX_EMBED_MAX_TOKENS";
/// Remote endpoint.
pub const ENV_ENDPOINT: &str = "AICORTEX_EMBED_ENDPOINT";
/// UTF-8 bytes per input token of the remote provider (spec 049 B-2).
pub const ENV_BYTES_PER_TOKEN: &str = "AICORTEX_EMBED_BYTES_PER_TOKEN";
/// Remote price in micro-units of the currency per million input tokens.
pub const ENV_PRICE: &str = "AICORTEX_EMBED_PRICE_MICROS_PER_MILLION_TOKENS";
/// Three-letter code of the currency the price is declared in.
pub const ENV_PRICE_CURRENCY: &str = "AICORTEX_EMBED_PRICE_CURRENCY";
/// The most the remote provider charges, in the unit of [`ENV_PRICE`] (049 B-5).
pub const ENV_MAX_PRICE: &str = "AICORTEX_EMBED_MAX_PRICE_MICROS_PER_MILLION_TOKENS";
/// Input tokens every remote request adds to those of its texts (049 B-5).
pub const ENV_OVERHEAD_TOKENS: &str = "AICORTEX_EMBED_REQUEST_OVERHEAD_TOKENS";

/// The identity every vector from one provider carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelShape {
    /// Model identity.
    pub id: ModelId,
    /// Vector width.
    pub dims: u16,
    /// Whether vectors are L2-normalized.
    pub normalized: bool,
}

/// The local provider's pinned artifacts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalConfig {
    /// What the vectors are.
    pub shape: ModelShape,
    /// The `models/` directory.
    pub models_dir: PathBuf,
    /// The embedding table.
    pub weights: WeightArtifact,
    /// The WordPiece vocabulary.
    pub tokenizer: WeightArtifact,
    /// Token budget per text.
    pub max_tokens: usize,
}

/// The remote provider's endpoint.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteConfig {
    /// What the vectors are.
    pub shape: ModelShape,
    /// The `https` endpoint; its host must be in the manifest ceiling.
    pub endpoint: String,
    /// Declared token counting: bytes per token, rounded up per text.
    /// Absent means the provider's pricing is unknown (spec 049 B-2).
    pub bytes_per_token: Option<NonZeroU32>,
    /// Declared price. Absent means the provider's pricing is unknown.
    pub price: Option<DeclaredPrice>,
    /// The provider's maximum price, in the currency of `price`.
    pub maximum_micros_per_million_tokens: Option<u64>,
    /// What every request adds to the tokens of its texts.
    pub request_overhead_tokens: Option<u64>,
}

impl RemoteConfig {
    /// The most a batch may cost, or what is not declared. Nothing is assumed:
    /// a pass that could cost more than its cap says must not start (049 B-4).
    ///
    /// # Errors
    ///
    /// The variable that is not set.
    pub fn batch_price(&self) -> Result<BatchPrice, String> {
        let unset = |name: &str| format!("{name} is not set");
        let price = self.price.as_ref().ok_or_else(|| unset(ENV_PRICE))?;
        Ok(BatchPrice {
            bytes_per_token: self
                .bytes_per_token
                .ok_or_else(|| unset(ENV_BYTES_PER_TOKEN))?
                .get(),
            maximum: DeclaredPrice {
                micros_per_million_tokens: self
                    .maximum_micros_per_million_tokens
                    .ok_or_else(|| unset(ENV_MAX_PRICE))?,
                currency: price.currency.clone(),
            },
            overhead_tokens: self
                .request_overhead_tokens
                .ok_or_else(|| unset(ENV_OVERHEAD_TOKENS))?,
        })
    }
}

/// The endpoint is redacted: it can carry a credential.
impl fmt::Debug for RemoteConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteConfig")
            .field("shape", &self.shape)
            .field("endpoint", &redacted_endpoint(&self.endpoint))
            .field("bytes_per_token", &self.bytes_per_token)
            .field("price", &self.price)
            .field("maximum", &self.maximum_micros_per_million_tokens)
            .field("overhead_tokens", &self.request_overhead_tokens)
            .finish()
    }
}

/// An operator's declared price for remote input tokens (spec 049 B-2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredPrice {
    /// Millionths of the currency's unit per million input tokens.
    pub micros_per_million_tokens: u64,
    /// Three-letter currency code.
    pub currency: String,
}

impl DeclaredPrice {
    /// The cost of `tokens`, rounded up to a whole micro-unit.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when the cost does not fit the integer range.
    pub fn cost_micros(&self, tokens: u64) -> Result<u64, Error> {
        let micros = u128::from(tokens)
            .saturating_mul(u128::from(self.micros_per_million_tokens))
            .div_ceil(1_000_000);
        u64::try_from(micros).map_err(|_| {
            Error::Config(format!(
                "the cost of {tokens} tokens at the price in {ENV_PRICE} exceeds the integer range"
            ))
        })
    }
}

/// The configured provider, before it is booted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbeddingConfig {
    /// No provider: capture stages no embedding work (spec 015 D-21).
    Disabled,
    /// In-process CPU inference, the default (B-5).
    Local(LocalConfig),
    /// A governed remote endpoint, opt-in (B-6).
    Remote(RemoteConfig),
}

/// A configured provider the manifest ceiling does not admit.
///
/// The name is stable so an operator, a test, and a chassis preflight
/// extension can all refer to the same failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityFailure {
    /// The named check, for example `embedding.remote.egress`.
    pub check: &'static str,
    /// The manifest service whose grant is missing.
    pub service: String,
    /// The host that was not admitted, or, when the endpoint names no valid
    /// host (the `.endpoint` checks), its scheme, host, and port with anything
    /// that can carry a credential removed.
    pub host: String,
}

impl fmt::Display for CapabilityFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.check.ends_with(".endpoint") {
            return write!(
                formatter,
                "{}: {:?} is not a supported https endpoint (an https URL on the standard port \
                 with a lowercase host), so no egress grant can admit it",
                self.check, self.host
            );
        }
        write!(
            formatter,
            "{}: the manifest ceiling grants service {} no http.egress to {}; add the host to \
             resources.egress and grant it to the service to enable this provider",
            self.check, self.service, self.host
        )
    }
}

impl std::error::Error for CapabilityFailure {}

impl From<CapabilityFailure> for Error {
    fn from(failure: CapabilityFailure) -> Self {
        Self::Denied(failure.to_string())
    }
}

impl EmbeddingConfig {
    /// Read the configuration.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] naming the variable that is missing or malformed.
    pub fn from_env(env: &dyn EnvReader) -> Result<Self, Error> {
        let provider = text(env, ENV_PROVIDER);
        let kind = match provider.as_deref() {
            None | Some("local") => Kind::Local,
            Some("remote") => Kind::Remote,
            Some("off") => return Ok(Self::Disabled),
            Some(other) => {
                return Err(Error::Config(format!(
                    "{ENV_PROVIDER} {other:?} is not local, remote, or off"
                )));
            }
        };
        let Some(model) = text(env, ENV_MODEL) else {
            if provider.is_some() {
                return Err(Error::Config(format!(
                    "{ENV_PROVIDER} selects a provider but {ENV_MODEL} is not set"
                )));
            }
            return Ok(Self::Disabled);
        };
        let shape = ModelShape {
            id: ModelId::new(model)?,
            dims: required(env, ENV_DIMS)?.parse().map_err(|_| {
                Error::Config(format!("{ENV_DIMS} must be an integer in 1..=65535"))
            })?,
            normalized: match text(env, ENV_NORMALIZED).as_deref() {
                None | Some("true") => true,
                Some("false") => false,
                Some(_) => {
                    return Err(Error::Config(format!(
                        "{ENV_NORMALIZED} must be true or false"
                    )));
                }
            },
        };
        if shape.dims == 0 {
            return Err(Error::Config(format!("{ENV_DIMS} must be at least 1")));
        }
        match kind {
            Kind::Remote => remote_config(env, shape),
            Kind::Local => {
                let models_dir =
                    PathBuf::from(text(env, ENV_MODELS_DIR).unwrap_or_else(|| "models".to_owned()));
                let artifact = |file, url, sha256| -> Result<WeightArtifact, Error> {
                    Ok(WeightArtifact {
                        path: models_dir.join(required(env, file)?),
                        url: required(env, url)?,
                        sha256: required(env, sha256)?,
                    })
                };
                let weights = artifact(ENV_WEIGHTS_FILE, ENV_WEIGHTS_URL, ENV_WEIGHTS_SHA256)?;
                let tokenizer =
                    artifact(ENV_TOKENIZER_FILE, ENV_TOKENIZER_URL, ENV_TOKENIZER_SHA256)?;
                weights.validate(&models_dir)?;
                tokenizer.validate(&models_dir)?;
                let max_tokens = match text(env, ENV_MAX_TOKENS) {
                    None => DEFAULT_MAX_TOKENS,
                    Some(raw) => raw.parse().map_err(|_| {
                        Error::Config(format!("{ENV_MAX_TOKENS} must be a whole number"))
                    })?,
                };
                Ok(Self::Local(LocalConfig {
                    shape,
                    models_dir,
                    weights,
                    tokenizer,
                    max_tokens,
                }))
            }
        }
    }

    /// Whether the manifest ceiling admits this configuration (B-5, B-6).
    ///
    /// A remote provider needs `http.egress` to its endpoint's host. A local
    /// provider needs none while its artifacts are present; an absent
    /// artifact needs its fetch host. The question is answered from the
    /// manifest and the artifact's existence, so no socket is opened and no
    /// boot is attempted. Whether a present artifact matches its pin is
    /// [`Self::check`]'s question, not the ceiling's.
    ///
    /// # Errors
    ///
    /// [`CapabilityFailure`] naming the check, the service, and the host. An
    /// endpoint that is not a supported `https` host is refused under the
    /// `.endpoint` check name and is never looked up in the manifest, so a
    /// malformed endpoint cannot be admitted by a malformed ceiling entry.
    pub fn check_ceiling(&self, manifest: &Manifest) -> Result<(), CapabilityFailure> {
        match self {
            Self::Disabled => Ok(()),
            Self::Remote(remote) => admit_endpoint(
                manifest,
                "embedding.remote.egress",
                "embedding.remote.endpoint",
                &remote.endpoint,
            ),
            Self::Local(local) => {
                for (artifact, egress_check, endpoint_check) in [
                    (
                        &local.weights,
                        "embedding.weights.egress",
                        "embedding.weights.endpoint",
                    ),
                    (
                        &local.tokenizer,
                        "embedding.tokenizer.egress",
                        "embedding.tokenizer.endpoint",
                    ),
                ] {
                    if is_absent(artifact) {
                        admit_endpoint(manifest, egress_check, endpoint_check, &artifact.url)?;
                    }
                }
                Ok(())
            }
        }
    }

    /// The full boot-time check: configuration shape, then the ceiling.
    ///
    /// This is the function a chassis preflight extension mounts. It never
    /// opens a socket and never mutates.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for an endpoint that is not a supported `https`
    /// host; [`Error::Denied`] carrying a [`CapabilityFailure`] when the
    /// ceiling does not admit the provider; [`Error::Integrity`] or
    /// [`Error::Io`] naming a present local artifact that does not match its
    /// pin or cannot be read, which is reported as what it is rather than as
    /// a missing egress grant.
    pub fn check(&self, manifest: &Manifest) -> Result<(), Error> {
        if let Self::Remote(remote) = self {
            parse_https_endpoint(&remote.endpoint)?;
        }
        self.check_ceiling(manifest).map_err(Error::from)?;
        if let Self::Local(local) = self {
            for artifact in [&local.weights, &local.tokenizer] {
                if !is_absent(artifact) {
                    artifact.verify()?;
                }
            }
        }
        Ok(())
    }

    /// The vectors this configuration promises, when a provider is set.
    #[must_use]
    pub const fn shape(&self) -> Option<&ModelShape> {
        match self {
            Self::Disabled => None,
            Self::Local(local) => Some(&local.shape),
            Self::Remote(remote) => Some(&remote.shape),
        }
    }

    /// Resolve the configured provider, once, at boot (B-4).
    ///
    /// A remote provider boots through `egress`, so a host the ceiling does
    /// not admit is refused here and never at first use (B-6).
    ///
    /// # Errors
    ///
    /// Artifact verification, tokenizer, or egress errors; [`Error::Config`]
    /// when a remote provider is configured without governed egress.
    pub async fn boot<T: EmbeddingTransport>(
        &self,
        egress: Option<&Governed<Egress>>,
        actor: &Sub,
        transport: T,
    ) -> Result<Option<ConfiguredProvider<T>>, Error> {
        match self {
            Self::Disabled => Ok(None),
            Self::Local(local) => {
                let engine = StaticEmbeddingEngine::from_artifact(
                    &local.tokenizer,
                    &local.models_dir,
                    local.shape.normalized,
                    local.max_tokens,
                )?;
                let provider = LocalProvider::boot(
                    local.shape.id.clone(),
                    local.shape.dims,
                    local.shape.normalized,
                    local.weights.clone(),
                    &local.models_dir,
                    engine,
                )?;
                Ok(Some(ConfiguredProvider::Local(provider)))
            }
            Self::Remote(remote) => {
                let egress = egress.ok_or_else(|| {
                    Error::Config(
                        "a remote embedding provider needs the kernel's governed egress".to_owned(),
                    )
                })?;
                let provider = RemoteProvider::boot(
                    remote.shape.id.clone(),
                    remote.shape.dims,
                    remote.shape.normalized,
                    remote.endpoint.clone(),
                    egress,
                    actor,
                    transport,
                )
                .await?;
                let provider = match remote.batch_price() {
                    Ok(price) => provider.with_price(price),
                    Err(_) => provider,
                };
                Ok(Some(ConfiguredProvider::Remote(provider)))
            }
        }
    }
}

/// The provider chosen by configuration.
#[derive(Debug)]
pub enum ConfiguredProvider<T> {
    /// In-process inference.
    Local(LocalProvider<StaticEmbeddingEngine>),
    /// Governed remote inference.
    Remote(RemoteProvider<T>),
}

impl<T: EmbeddingTransport> EmbeddingProvider for ConfiguredProvider<T> {
    fn id(&self) -> ModelId {
        match self {
            Self::Local(provider) => provider.id(),
            Self::Remote(provider) => provider.id(),
        }
    }

    fn dims(&self) -> u16 {
        match self {
            Self::Local(provider) => provider.dims(),
            Self::Remote(provider) => provider.dims(),
        }
    }

    fn normalized(&self) -> bool {
        match self {
            Self::Local(provider) => provider.normalized(),
            Self::Remote(provider) => provider.normalized(),
        }
    }

    async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
        match self {
            Self::Local(provider) => provider.embed(batch).await,
            Self::Remote(provider) => provider.embed(batch).await,
        }
    }

    fn billing(&self) -> Billing {
        match self {
            Self::Local(provider) => provider.billing(),
            Self::Remote(provider) => provider.billing(),
        }
    }

    async fn embed_billed(&self, batch: &[&str]) -> Result<Embedded, Error> {
        match self {
            Self::Local(provider) => provider.embed_billed(batch).await,
            Self::Remote(provider) => provider.embed_billed(batch).await,
        }
    }
}

/// A transport for builds that link no remote client.
///
/// Booting a remote provider with it still performs the governed egress
/// admission, then every call fails with a configuration error.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoTransport;

impl EmbeddingTransport for NoTransport {
    async fn embed(
        &self,
        _permit: &rahi_kernel::Permit,
        _path: &str,
        _model: &ModelId,
        _batch: &[&str],
    ) -> Result<Vec<Vector>, Error> {
        Err(Error::Config(
            "this build links no remote embedding transport".to_owned(),
        ))
    }
}

enum Kind {
    Local,
    Remote,
}

fn text(env: &dyn EnvReader, key: &str) -> Option<String> {
    env.get(key)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn remote_config(env: &dyn EnvReader, shape: ModelShape) -> Result<EmbeddingConfig, Error> {
    let price = declared_price(env)?;
    let maximum = whole(env, ENV_MAX_PRICE)?;
    if maximum.is_some_and(|most| {
        price
            .as_ref()
            .is_none_or(|price| most < price.micros_per_million_tokens)
    }) {
        return Err(Error::Config(format!(
            "{ENV_MAX_PRICE} needs a price in {ENV_PRICE} that is not above it"
        )));
    }
    Ok(EmbeddingConfig::Remote(RemoteConfig {
        shape,
        endpoint: required(env, ENV_ENDPOINT)?,
        bytes_per_token: text(env, ENV_BYTES_PER_TOKEN)
            .map(|raw| {
                raw.parse().map_err(|_| {
                    Error::Config(format!(
                        "{ENV_BYTES_PER_TOKEN} must be a whole number of at least 1"
                    ))
                })
            })
            .transpose()?,
        price,
        maximum_micros_per_million_tokens: maximum,
        request_overhead_tokens: whole(env, ENV_OVERHEAD_TOKENS)?,
    }))
}

fn whole(env: &dyn EnvReader, key: &str) -> Result<Option<u64>, Error> {
    text(env, key)
        .map(|raw| {
            raw.parse()
                .map_err(|_| Error::Config(format!("{key} must be a whole number of at least 0")))
        })
        .transpose()
}

fn declared_price(env: &dyn EnvReader) -> Result<Option<DeclaredPrice>, Error> {
    let Some(raw) = text(env, ENV_PRICE) else {
        return Ok(None);
    };
    let micros_per_million_tokens = raw.parse().map_err(|_| {
        Error::Config(format!(
            "{ENV_PRICE} must be a whole, non-negative number of micro-units"
        ))
    })?;
    let currency = required(env, ENV_PRICE_CURRENCY)?;
    if currency.len() != 3 || !currency.bytes().all(|byte| byte.is_ascii_uppercase()) {
        return Err(Error::Config(format!(
            "{ENV_PRICE_CURRENCY} must be a three-letter uppercase currency code"
        )));
    }
    Ok(Some(DeclaredPrice {
        micros_per_million_tokens,
        currency,
    }))
}

fn required(env: &dyn EnvReader, key: &str) -> Result<String, Error> {
    text(env, key).ok_or_else(|| Error::Config(format!("{key} is required and not set")))
}

/// Whether the artifact is definitely missing. Any other failure to inspect
/// it (a permission problem on a parent directory, say) counts as present
/// here, so the ceiling never blames a missing egress grant for it;
/// [`EmbeddingConfig::check`] then verifies the artifact and reports the real
/// I/O error.
pub(crate) fn is_absent(artifact: &WeightArtifact) -> bool {
    matches!(
        std::fs::symlink_metadata(&artifact.path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

fn admit_endpoint(
    manifest: &Manifest,
    egress_check: &'static str,
    endpoint_check: &'static str,
    endpoint: &str,
) -> Result<(), CapabilityFailure> {
    match parse_https_endpoint(endpoint) {
        Ok(parsed) => admit(manifest, egress_check, &parsed.host),
        Err(_) => Err(CapabilityFailure {
            check: endpoint_check,
            service: EMBEDDING_SERVICE.to_owned(),
            host: redacted_endpoint(endpoint),
        }),
    }
}

fn admit(manifest: &Manifest, check: &'static str, host: &str) -> Result<(), CapabilityFailure> {
    let granted = ServiceName::parse(EMBEDDING_SERVICE)
        .is_ok_and(|service| manifest.covers(&service, CapabilityKind::HttpEgress, host));
    if granted {
        Ok(())
    } else {
        Err(CapabilityFailure {
            check,
            service: EMBEDDING_SERVICE.to_owned(),
            host: host.to_owned(),
        })
    }
}

//! The dry run of a re-embedding pass (spec 049 B-2, B-3).
//!
//! [`preview_reembedding`] answers what a pass over one scope would do under
//! a target revision and what it would cost, before anything is staged. It
//! takes the provider's configuration, never a provider, and a [`ReadStore`],
//! never a write handle: a preview can neither call a provider nor write or
//! enqueue a row, by construction.
//!
//! Money is integer micro-units of the declared currency. Prices are operator
//! configuration and are never fetched. Where the configuration does not say
//! how the provider counts tokens or what one costs, the preview reports the
//! price as unknown and does not guess.

use aicortex_store::{ReadStore, reembedding_page};
use rahi_types::Error;

use crate::chunk::Chunker;
use crate::config::{
    DeclaredPrice, ENV_BYTES_PER_TOKEN, ENV_PRICE, EmbeddingConfig, LocalConfig, RemoteConfig,
    is_absent,
};
use crate::registry::ModelRevision;
use crate::wordpiece::WordPiece;
use crate::worker::embeddable_chunks;

/// Memories read per store page. A page holds bodies, so it is smaller than
/// a staging batch, which holds identifiers.
const PAGE: u32 = 50;

/// What the pass would cost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CostEstimate {
    /// The provider runs in process: the pass costs nothing (B-3).
    Local,
    /// The estimate at the declared price, rounded up to a whole micro-unit.
    Declared {
        /// Millionths of the currency's unit.
        micros: u64,
        /// The declared currency code.
        currency: String,
    },
    /// `pricing unknown`: the configuration does not say enough to estimate.
    Unknown {
        /// What is missing, for the operator.
        reason: String,
    },
}

/// What a re-embedding pass over one scope would do.
///
/// Each memory is read once and classified from that one read. The scope can
/// change between pages, so the figures are an observation, not a snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReembeddingPreview {
    /// The scope.
    pub scope_id: String,
    /// The revision the pass would embed under.
    pub target: ModelRevision,
    /// Live memories in the scope.
    pub memories: u64,
    /// Live memories without a vector that the worker would refuse before
    /// calling the provider (no text, or above its chunk or payload bound).
    /// None of their chunks is counted.
    pub refused_memories: u64,
    /// Chunks in the scope: those embedded plus those to embed.
    pub chunks: u64,
    /// Chunks that already have a vector under the target revision.
    pub embedded_chunks: u64,
    /// Chunks the pass would send to the provider, each counted once.
    pub chunks_to_embed: u64,
    /// Estimated input tokens, or `None` when no token counting is known.
    pub input_tokens: Option<u64>,
    /// The estimated cost.
    pub cost: CostEstimate,
}

/// Preview a re-embedding pass over `scope_id` for the active `target`.
///
/// `chunker` must be the worker's own, so the preview counts the chunks the
/// pass would send.
///
/// # Errors
///
/// [`Error::Validation`] when `target` is not active, which is the only
/// revision a pass can run for (015 B-9); store errors; artifact errors for a
/// local tokenizer that is present but fails its pin; [`Error::Config`] when
/// the estimate exceeds the integer range.
pub async fn preview_reembedding(
    store: &impl ReadStore,
    config: &EmbeddingConfig,
    chunker: &Chunker,
    scope_id: &str,
    target: &ModelRevision,
) -> Result<ReembeddingPreview, Error> {
    if !target.active {
        return Err(Error::Validation(
            "a re-embedding preview requires an active target model revision".to_owned(),
        ));
    }
    let rates = Rates::of(config, target)?;
    let mut preview = ReembeddingPreview {
        scope_id: scope_id.to_owned(),
        target: target.clone(),
        memories: 0,
        refused_memories: 0,
        chunks: 0,
        embedded_chunks: 0,
        chunks_to_embed: 0,
        input_tokens: None,
        cost: CostEstimate::Local,
    };
    let mut tokens = 0_u64;
    let mut after = None;
    loop {
        let page = reembedding_page(store, scope_id, target.revision, after, PAGE).await?;
        let Some(last) = page.last() else {
            break;
        };
        after = Some(last.memory_id);
        for candidate in page {
            preview.memories = preview.memories.saturating_add(1);
            preview.embedded_chunks = preview
                .embedded_chunks
                .saturating_add(candidate.embedded_chunks);
            let Some(memory) = candidate.unembedded else {
                continue;
            };
            let Ok(chunks) = embeddable_chunks(chunker, target.dims, &memory) else {
                preview.refused_memories = preview.refused_memories.saturating_add(1);
                continue;
            };
            for chunk in chunks {
                preview.chunks_to_embed = preview.chunks_to_embed.saturating_add(1);
                tokens = tokens.saturating_add(rates.counting.count(&chunk.text));
            }
        }
    }
    preview.chunks = preview
        .embedded_chunks
        .saturating_add(preview.chunks_to_embed);
    preview.input_tokens = (!matches!(rates.counting, Counting::Unknown)).then_some(tokens);
    preview.cost = match rates.price {
        Price::Local => CostEstimate::Local,
        Price::Unknown(reason) => CostEstimate::Unknown { reason },
        Price::Declared(price) => CostEstimate::Declared {
            micros: price.cost_micros(tokens)?,
            currency: price.currency,
        },
    };
    Ok(preview)
}

/// How the active revision's provider counts and charges.
struct Rates {
    counting: Counting,
    price: Price,
}

enum Counting {
    WordPiece {
        tokenizer: Box<WordPiece>,
        max_tokens: usize,
    },
    BytesPerToken(u32),
    Unknown,
}

enum Price {
    Local,
    Declared(DeclaredPrice),
    Unknown(String),
}

impl Rates {
    /// A configuration speaks only for the model it names. When another model
    /// is active, neither its tokens nor its price are known here.
    fn of(config: &EmbeddingConfig, target: &ModelRevision) -> Result<Self, Error> {
        let serves = config.shape().is_some_and(|shape| {
            shape.id == target.model_id
                && shape.dims == target.dims
                && shape.normalized == target.normalized
        });
        match config {
            EmbeddingConfig::Local(local) if serves => Self::local(local),
            EmbeddingConfig::Remote(remote) if serves => Ok(Self::remote(remote)),
            _ => Ok(Self {
                counting: Counting::Unknown,
                price: Price::Unknown(
                    "the configured provider does not serve the active model".to_owned(),
                ),
            }),
        }
    }

    fn local(local: &LocalConfig) -> Result<Self, Error> {
        let counting = if is_absent(&local.tokenizer) {
            Counting::Unknown
        } else {
            Counting::WordPiece {
                tokenizer: Box::new(WordPiece::from_json(
                    &local.tokenizer.read_verified(&local.models_dir)?,
                )?),
                max_tokens: local.max_tokens,
            }
        };
        Ok(Self {
            counting,
            price: Price::Local,
        })
    }

    fn remote(remote: &RemoteConfig) -> Self {
        Self {
            counting: remote.bytes_per_token.map_or(Counting::Unknown, |bytes| {
                Counting::BytesPerToken(bytes.get())
            }),
            price: match (&remote.price, remote.bytes_per_token) {
                (Some(price), Some(_)) => Price::Declared(price.clone()),
                (None, _) => Price::Unknown(format!("{ENV_PRICE} is not set")),
                (_, None) => Price::Unknown(format!("{ENV_BYTES_PER_TOKEN} is not set")),
            },
        }
    }
}

impl Counting {
    fn count(&self, text: &str) -> u64 {
        match self {
            Self::WordPiece {
                tokenizer,
                max_tokens,
            } => u64::try_from(tokenizer.encode(text, *max_tokens).len()).unwrap_or(u64::MAX),
            Self::BytesPerToken(bytes) => u64::try_from(text.len())
                .unwrap_or(u64::MAX)
                .div_ceil(u64::from(*bytes)),
            Self::Unknown => 0,
        }
    }
}

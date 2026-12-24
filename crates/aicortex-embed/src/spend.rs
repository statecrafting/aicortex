//! What a batch may cost, and how work waits when nothing may be spent on it
//! (spec 049 B-4, B-5, B-8).
//!
//! The worker asks for a debit before each remote batch of a re-embedding
//! pass, at the ceiling computed here. The debit itself is one statement in
//! `aicortex-store`, so no code here can admit two batches against the same
//! remainder.

use std::time::Duration;

use rahi_store::RetryPolicy;
use rahi_types::Error;

use crate::config::DeclaredPrice;
use crate::provider::Vector;

/// How long work of a pass waits at first when it is held: Rahi waits between
/// half of this and all of it.
const HOLD_BASE: Duration = Duration::from_secs(60 * 60);

/// The longest wait of held work. Every check of a held item writes an attempt
/// record, so a pass left paused must not be checked often (049 D-18).
const HOLD_CAP: Duration = Duration::from_secs(24 * 60 * 60);

/// The most a provider may charge for a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchPrice {
    /// The fewest UTF-8 bytes one input token stands for, at least one. Fewer
    /// bytes per token make a higher ceiling.
    pub bytes_per_token: u32,
    /// The provider's maximum price.
    pub maximum: DeclaredPrice,
    /// Input tokens every request adds to those of its texts.
    pub overhead_tokens: u64,
}

impl BatchPrice {
    /// The ceiling of a batch in micro-units, rounded up.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for a zero token size or a cost outside the integer
    /// range.
    pub fn ceiling_micros(&self, batch: &[&str]) -> Result<u64, Error> {
        if self.bytes_per_token == 0 {
            return Err(Error::Config(
                "a token stands for at least one byte".to_owned(),
            ));
        }
        let tokens = batch.iter().fold(self.overhead_tokens, |sum, text| {
            let bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
            sum.saturating_add(bytes.div_ceil(u64::from(self.bytes_per_token)))
        });
        self.maximum.cost_micros(tokens)
    }
}

/// Whether a provider's calls cost money.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Billing {
    /// The provider runs in this process: a pass needs no cap (B-3).
    InProcess,
    /// Every call may be billed. Without a price no batch of a pass is
    /// admitted (B-4).
    Remote(Option<BatchPrice>),
}

/// What a provider returned for one batch.
#[derive(Clone, Debug, PartialEq)]
pub struct Embedded {
    /// One vector per input, in order.
    pub vectors: Vec<Vector>,
    /// The input tokens the provider says it billed, if it says.
    pub billed_tokens: Option<u64>,
}

/// Held work never becomes dead, whatever its attempt count is.
pub(crate) const HOLD: RetryPolicy = RetryPolicy {
    max_attempts: u32::MAX,
    base: HOLD_BASE,
    cap: HOLD_CAP,
};

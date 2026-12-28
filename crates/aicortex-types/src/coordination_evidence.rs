//! What a coordination event rests on (spec 045 B-6).
//!
//! A reference says what was seen, and at which revision. It is no verdict on
//! what it names: assessing evidence is a separate step (B-7).

use rahi_types::UnixSeconds;
use serde::{Deserialize, Serialize};

use crate::claim_time::closed_vocabulary;
use crate::error::{Result, TypeError};

/// The longest text of a reference, in bytes.
const MAX_TEXT: usize = 2048;

/// Refuse text that is empty, padded, too long, or has a control character.
pub(crate) fn checked_text(field: &'static str, text: &str) -> Result<()> {
    let reason = if text.is_empty() {
        "is empty"
    } else if text.len() > MAX_TEXT {
        "is over the 2048 byte ceiling"
    } else if text.trim() != text || text.chars().any(char::is_control) {
        "is padded or carries a control character"
    } else {
        return Ok(());
    };
    Err(TypeError::Invalid {
        field,
        reason: reason.to_owned(),
    })
}

/// Refuse a URI reference with white space, or with a user or password in it.
/// The refusal does not repeat the text, which may hold a credential.
pub(crate) fn checked_uri(field: &'static str, text: &str) -> Result<()> {
    checked_text(field, text)?;
    let authority = text.split_once("//").map_or("", |(_, rest)| {
        rest.split(['/', '?', '#']).next().unwrap_or("")
    });
    if text.chars().any(char::is_whitespace) || authority.contains('@') {
        return Err(TypeError::Invalid {
            field,
            reason: "is not a URI reference without credentials".to_owned(),
        });
    }
    Ok(())
}

closed_vocabulary! {
    /// The hash a Git repository names its objects by.
    GitAlgorithm, "algorithm", GIT_ALGORITHMS {
        /// 40 hexadecimal digits.
        Sha1 => "sha1",
        /// 64 hexadecimal digits.
        Sha256 => "sha256",
    }
}

/// One thing that was seen. Its fields are checked when a
/// [`crate::CoordinationPayload`] takes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EvidenceRef {
    /// Committed content. It does not change.
    Git {
        /// The repository's canonical identity, not a local path.
        repository: String,
        /// How its objects are named.
        algorithm: GitAlgorithm,
        /// The full commit id.
        commit: String,
        /// The full tree id.
        tree: String,
        /// A path in the tree.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// The blob at that path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blob: Option<String>,
        /// A branch that was seen to hold the commit. It moves.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    /// Content that was not committed. It may be different by now.
    Uncommitted {
        /// The repository's canonical identity.
        repository: String,
        /// The checkout or run it was seen in.
        checkout: String,
        /// A path in it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// An object at a provider, at one revision.
    Provider {
        /// The provider's host.
        host: String,
        /// The provider's immutable id of the repository, not its name.
        repository: String,
        /// What it is there: a pull request, a check run, a review.
        object: String,
        /// The provider's immutable id of it.
        id: String,
        /// Its revision, or a digest of the response.
        revision: String,
        /// The head commit that a result belongs to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<String>,
        /// The base commit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        /// When it was fetched.
        fetched_at: UnixSeconds,
        /// What the fetch was allowed to see.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authorization: Option<String>,
        /// Where to look. It identifies nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
}

impl EvidenceRef {
    /// Whether what it names can change under the same reference.
    #[must_use]
    pub const fn is_mutable(&self) -> bool {
        matches!(self, Self::Uncommitted { .. })
    }

    /// Check every field.
    pub(crate) fn check(&self) -> Result<()> {
        match self {
            Self::Git {
                repository,
                algorithm,
                commit,
                tree,
                path,
                blob,
                branch,
            } => {
                checked_uri("evidence.repository", repository)?;
                object_id("evidence.commit", *algorithm, commit)?;
                object_id("evidence.tree", *algorithm, tree)?;
                if let Some(blob) = blob {
                    object_id("evidence.blob", *algorithm, blob)?;
                    if path.is_none() {
                        return Err(TypeError::MissingField {
                            field: "evidence.path",
                            context: "a blob",
                        });
                    }
                }
                optional("evidence.path", path.as_ref())?;
                optional("evidence.branch", branch.as_ref())
            }
            Self::Uncommitted {
                repository,
                checkout,
                path,
            } => {
                checked_uri("evidence.repository", repository)?;
                checked_text("evidence.checkout", checkout)?;
                optional("evidence.path", path.as_ref())
            }
            Self::Provider {
                host,
                repository,
                object,
                id,
                revision,
                head,
                base,
                fetched_at: _,
                authorization,
                url,
            } => {
                checked_text("evidence.host", host)?;
                checked_text("evidence.repository", repository)?;
                checked_text("evidence.object", object)?;
                checked_text("evidence.id", id)?;
                checked_text("evidence.revision", revision)?;
                optional("evidence.head", head.as_ref())?;
                optional("evidence.base", base.as_ref())?;
                optional("evidence.authorization", authorization.as_ref())?;
                url.as_ref()
                    .map_or(Ok(()), |url| checked_uri("evidence.url", url))
            }
        }
    }
}

fn optional(field: &'static str, text: Option<&String>) -> Result<()> {
    text.map_or(Ok(()), |text| checked_text(field, text))
}

/// A full object id: a branch name or a short id is not one.
fn object_id(field: &'static str, algorithm: GitAlgorithm, id: &str) -> Result<()> {
    let digits = match algorithm {
        GitAlgorithm::Sha1 => 40,
        GitAlgorithm::Sha256 => 64,
    };
    let hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    if id.len() == digits && id.bytes().all(hex) {
        return Ok(());
    }
    Err(TypeError::Invalid {
        field,
        reason: format!("{id:?} is not a full {algorithm} object id"),
    })
}

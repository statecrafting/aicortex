//! Remote inference through the kernel's egress decision.

use std::fmt;

use rahi_kernel::{Egress, Governed, Permit};
use rahi_types::{Error, Sub};

use crate::provider::{EmbeddingProvider, ModelId, Vector, validate_batch};
use crate::spend::{BatchPrice, Billing, Embedded};

/// The application-selected HTTP client.
///
/// The transport receives the kernel permit and cannot be called by
/// [`RemoteProvider`] until boot has admitted the configured host.
#[allow(async_fn_in_trait)]
pub trait EmbeddingTransport: Send + Sync {
    /// Submit a batch to `https://{permit.host()}{path}` on the standard HTTPS
    /// port.
    ///
    /// Implementations must construct the destination from these components,
    /// disable redirects, and never accept a second authority from a response
    /// or model payload.
    async fn embed(
        &self,
        permit: &Permit,
        path: &str,
        model: &ModelId,
        batch: &[&str],
    ) -> Result<Vec<Vector>, Error>;

    /// [`Self::embed`], with the input tokens the provider says it billed. A
    /// transport that can read them overrides this.
    async fn embed_billed(
        &self,
        permit: &Permit,
        path: &str,
        model: &ModelId,
        batch: &[&str],
    ) -> Result<Embedded, Error> {
        Ok(Embedded {
            vectors: self.embed(permit, path, model, batch).await?,
            billed_tokens: None,
        })
    }
}

/// An opt-in provider whose destination is admitted once at boot.
#[derive(Clone)]
pub struct RemoteProvider<T> {
    id: ModelId,
    dims: u16,
    normalized: bool,
    path: String,
    permit: Permit,
    transport: T,
    price: Option<BatchPrice>,
}

/// The path is left out: a query can carry a credential.
impl<T: fmt::Debug> fmt::Debug for RemoteProvider<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteProvider")
            .field("id", &self.id)
            .field("dims", &self.dims)
            .field("normalized", &self.normalized)
            .field("permit", &self.permit)
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

impl<T> RemoteProvider<T> {
    /// Resolve the configured endpoint through `Governed<Egress>`.
    ///
    /// This is the boot boundary. A host absent from the manifest ceiling is
    /// denied here, before the provider can process a memory.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for an invalid HTTPS endpoint or zero dimensions;
    /// [`Error::Denied`] when the manifest does not admit its host.
    pub async fn boot(
        id: ModelId,
        dims: u16,
        normalized: bool,
        endpoint: impl Into<String>,
        egress: &Governed<Egress>,
        actor: &Sub,
        transport: T,
    ) -> Result<Self, Error> {
        if dims == 0 {
            return Err(Error::Config(
                "an embedding model must declare at least one dimension".to_owned(),
            ));
        }
        let endpoint = endpoint.into();
        let parsed = parse_https_endpoint(&endpoint)?;
        let permit = egress.permit(actor, &parsed.host).await?;
        Ok(Self {
            id,
            dims,
            normalized,
            path: parsed.path,
            permit,
            transport,
            price: None,
        })
    }

    /// Declare the most a batch may cost. Without it, no batch of a
    /// re-embedding pass is admitted (spec 049 B-4).
    #[must_use]
    pub fn with_price(mut self, price: BatchPrice) -> Self {
        self.price = Some(price);
        self
    }

    /// The admitted host, for preflight reporting.
    #[must_use]
    pub fn host(&self) -> &str {
        self.permit.host()
    }
}

impl<T: EmbeddingTransport> EmbeddingProvider for RemoteProvider<T> {
    fn id(&self) -> ModelId {
        self.id.clone()
    }

    fn dims(&self) -> u16 {
        self.dims
    }

    fn normalized(&self) -> bool {
        self.normalized
    }

    async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
        let vectors = self
            .transport
            .embed(&self.permit, &self.path, &self.id, batch)
            .await?;
        validate_batch(self, batch.len(), &vectors)?;
        Ok(vectors)
    }

    fn billing(&self) -> Billing {
        Billing::Remote(self.price.clone())
    }

    async fn embed_billed(&self, batch: &[&str]) -> Result<Embedded, Error> {
        // The worker validates the vectors once the batch is settled: an
        // unusable answer is billed as well.
        self.transport
            .embed_billed(&self.permit, &self.path, &self.id, batch)
            .await
    }
}

pub(crate) struct ParsedEndpoint {
    pub(crate) host: String,
    pub(crate) path: String,
}

/// What of a configured endpoint may appear in an error or debug output: the
/// scheme, host, and port. Userinfo, path, query, and fragment can each carry
/// a credential, and a text that cannot be split with certainty is not shown.
pub(crate) fn redacted_endpoint(endpoint: &str) -> String {
    const HIDDEN: &str = "[redacted]";
    let (scheme, rest) = match endpoint.split_once("://") {
        Some((scheme, rest))
            if !scheme.is_empty() && scheme.bytes().all(|byte| byte.is_ascii_alphabetic()) =>
        {
            (Some(scheme), rest)
        }
        Some(_) => return HIDDEN.to_owned(),
        None => (None, endpoint),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_port)| host_port);
    let (host, port) = host_port
        .split_once(':')
        .map_or((host_port, None), |(host, port)| (host, Some(port)));
    // An unencoded `/`, `?`, or `#` inside a password ends the authority
    // early, which leaves the user name and the password's start looking like
    // a host and a port.
    let split_password = !authority.contains('@') && port.is_some() && tail.contains('@');
    let host_is_plain = !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    let port_is_plain =
        port.is_none_or(|port| !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()));
    // Without a scheme, only something shaped like a host name is shown, so a
    // bare key set in the endpoint variable is not echoed.
    let recognisable = scheme.is_some() || host.contains('.') || host == "localhost";
    let shown = if split_password || !host_is_plain || !port_is_plain || !recognisable {
        HIDDEN
    } else {
        host_port
    };
    scheme.map_or_else(|| shown.to_owned(), |scheme| format!("{scheme}://{shown}"))
}

pub(crate) fn parse_https_endpoint(endpoint: &str) -> Result<ParsedEndpoint, Error> {
    let shown = redacted_endpoint(endpoint);
    let authority = endpoint.strip_prefix("https://").ok_or_else(|| {
        Error::Config(format!(
            "remote embedding endpoint {shown:?} must use https"
        ))
    })?;
    let (host_port, path) = authority
        .find('/')
        .map_or((authority, "/"), |index| authority.split_at(index));
    if host_port.is_empty() || host_port.contains('@') || host_port.starts_with('[') {
        return Err(Error::Config(format!(
            "remote embedding endpoint {shown:?} does not name a supported host"
        )));
    }
    if host_port.contains(':') {
        return Err(Error::Config(format!(
            "remote embedding endpoint {shown:?} must use the standard HTTPS port"
        )));
    }
    let host = host_port;
    if host.is_empty()
        || !host.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'
        })
        || host.starts_with('.')
        || host.ends_with('.')
        || host.split('.').any(|label| label.is_empty())
    {
        return Err(Error::Config(format!(
            "remote embedding endpoint {shown:?} has an invalid lowercase host"
        )));
    }
    if path.contains('#')
        || path.starts_with("//")
        || path
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
    {
        return Err(Error::Config(format!(
            "remote embedding endpoint {shown:?} has an invalid path"
        )));
    }
    Ok(ParsedEndpoint {
        host: host.to_owned(),
        path: path.to_owned(),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_validation_rejects_ambiguous_authorities() {
        for endpoint in [
            "http://models.example/embed",
            "https://models.example:abc/embed",
            "https://models.example:8443/embed",
            "https://a..b/embed",
            "https://models.example./embed",
            "https://models.example//other",
            "https://models.example/embed with-space",
            "https://models.example/embed\r\nX-Injected: 1",
        ] {
            assert!(parse_https_endpoint(endpoint).is_err(), "{endpoint}");
        }
    }

    #[test]
    fn endpoint_is_split_into_admitted_components() {
        let endpoint =
            parse_https_endpoint("https://models.example/v1/embed?x=1").expect("valid endpoint");
        assert_eq!(endpoint.host, "models.example");
        assert_eq!(endpoint.path, "/v1/embed?x=1");
    }
}

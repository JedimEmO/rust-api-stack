//! The HTTP port through which keys and provider documents are fetched.

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use std::time::Duration;
use thiserror::Error;

/// An HTTP client for requests to URLs that another party supplies.
///
/// `ras-jwt-core` and `ras-identity-oidc` send every outbound request through this
/// trait and never build a client of their own. Implement it over a client that fits
/// your network policy, and pass it in as `Arc<dyn HttpClient>`.
///
/// An implementation should:
///
/// - Not follow redirects. A redirect answer is returned as it is, and the callers
///   here treat any status other than 2xx as a failure. A client that follows
///   redirects replays a token request, client secret included, to wherever the
///   redirect points.
/// - Bound the response size and the total time. The callers apply their own limits
///   on top ([`HttpLimits`]), but only after the body has been read into memory.
/// - Leave the status code alone; the caller inspects it.
#[async_trait]
pub trait HttpClient: Send + Sync {
    /// Sends `request` and returns the response with its whole body.
    async fn execute(
        &self,
        request: http::Request<Vec<u8>>,
    ) -> Result<http::Response<Vec<u8>>, HttpClientError>;
}

/// A failed HTTP exchange.
///
/// The `Display` text is the message alone. Put URLs and other detail in the source,
/// where they reach logs but not error strings that may be shown to a caller.
#[derive(Debug, Error)]
#[error("{message}")]
pub struct HttpClientError {
    message: String,
    #[source]
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl HttpClientError {
    /// An error with a message that is safe to show.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    /// An error with a safe message and the underlying cause.
    pub fn with_source(
        message: impl Into<String>,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self {
            message: message.into(),
            source: Some(source.into()),
        }
    }
}

/// Limits a caller applies to one exchange, whatever the client does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpLimits {
    /// Longest time to wait for the whole response.
    pub timeout: Duration,
    /// Largest response body accepted, in bytes.
    pub max_response_bytes: usize,
}

impl Default for HttpLimits {
    /// Ten seconds and 1 MiB.
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            max_response_bytes: 1024 * 1024,
        }
    }
}

/// Sends `request` under `limits` and returns the body of a 2xx response.
///
/// Fails on a transport error, a timeout, any status outside 200 to 299 (a redirect
/// included), and a body larger than the limit.
pub async fn fetch(
    client: &dyn HttpClient,
    request: http::Request<Vec<u8>>,
    limits: HttpLimits,
) -> Result<Vec<u8>, HttpClientError> {
    let response = tokio::time::timeout(limits.timeout, client.execute(request))
        .await
        .map_err(|_| HttpClientError::new("request timed out"))??;
    let status = response.status();
    if !status.is_success() {
        return Err(HttpClientError::new(format!(
            "unexpected status {}",
            status.as_u16()
        )));
    }
    let body = response.into_body();
    if body.len() > limits.max_response_bytes {
        return Err(HttpClientError::new("response is too large"));
    }
    Ok(body)
}

/// Sends a `GET` for a JSON document and deserializes the answer.
pub async fn get_json<T: DeserializeOwned>(
    client: &dyn HttpClient,
    url: &str,
    limits: HttpLimits,
) -> Result<T, HttpClientError> {
    let request = http::Request::builder()
        .method(http::Method::GET)
        .uri(url)
        .header(http::header::ACCEPT, "application/json")
        .body(Vec::new())
        .map_err(|err| HttpClientError::with_source("invalid request URL", err))?;
    let body = fetch(client, request, limits).await?;
    serde_json::from_slice(&body)
        .map_err(|err| HttpClientError::with_source("response is not the expected JSON", err))
}

#[cfg(feature = "reqwest-no-provider")]
pub use reqwest_client::ReqwestHttpClient;

#[cfg(feature = "reqwest-no-provider")]
mod reqwest_client {
    use super::{HttpClient, HttpClientError, HttpLimits};
    use async_trait::async_trait;

    /// An [`HttpClient`] over `reqwest` that does not follow redirects.
    ///
    /// It applies a total timeout and stops reading a body at the size limit. It does
    /// not restrict which addresses it connects to; a service that fetches from URLs
    /// its tenants supply needs a client that refuses private and loopback addresses.
    #[derive(Clone, Debug)]
    pub struct ReqwestHttpClient {
        client: reqwest::Client,
        max_response_bytes: usize,
    }

    impl ReqwestHttpClient {
        /// A client with the limits of [`HttpLimits::default`].
        ///
        /// # Panics
        ///
        /// With the `reqwest-no-provider` feature alone, rustls takes its crypto provider
        /// from the process, and reqwest panics when none is installed. Call
        /// `rustls::crypto::CryptoProvider::install_default` first.
        pub fn new() -> Result<Self, HttpClientError> {
            Self::with_limits(HttpLimits::default())
        }

        /// A client with the given timeout and size limit.
        pub fn with_limits(limits: HttpLimits) -> Result<Self, HttpClientError> {
            let client = reqwest::Client::builder()
                .timeout(limits.timeout)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|err| HttpClientError::with_source("failed to build HTTP client", err))?;
            Ok(Self {
                client,
                max_response_bytes: limits.max_response_bytes,
            })
        }

        /// Wraps a `reqwest::Client` you configured. Disable redirects on it.
        pub fn from_client(client: reqwest::Client, max_response_bytes: usize) -> Self {
            Self {
                client,
                max_response_bytes,
            }
        }
    }

    #[async_trait]
    impl HttpClient for ReqwestHttpClient {
        async fn execute(
            &self,
            request: http::Request<Vec<u8>>,
        ) -> Result<http::Response<Vec<u8>>, HttpClientError> {
            let request = reqwest::Request::try_from(request)
                .map_err(|err| HttpClientError::with_source("invalid request", err))?;
            let mut response = self
                .client
                .execute(request)
                .await
                .map_err(|err| HttpClientError::with_source("upstream request failed", err))?;

            let mut builder = http::Response::builder().status(response.status());
            if let Some(headers) = builder.headers_mut() {
                *headers = response.headers().clone();
            }
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|err| HttpClientError::with_source("upstream response failed", err))?
            {
                if body.len() + chunk.len() > self.max_response_bytes {
                    return Err(HttpClientError::new("response is too large"));
                }
                body.extend_from_slice(&chunk);
            }
            builder
                .body(body)
                .map_err(|err| HttpClientError::with_source("invalid response", err))
        }
    }
}

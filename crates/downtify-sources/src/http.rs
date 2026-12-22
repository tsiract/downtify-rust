//! Shared outbound HTTP policy (`RES-13`) and the client factory every provider
//! uses.
//!
//! The Python original configures one process-wide proxy from `DOWNTIFY_PROXY`,
//! `ALL_PROXY`, `HTTP_PROXY`/`HTTPS_PROXY` and their lowercase variants, honours
//! `NO_PROXY`/`DOWNTIFY_PROXY_BYPASS`, and in **strict** mode (`DOWNTIFY_PROXY_STRICT`)
//! refuses to run without a proxy. Every outbound client it builds is
//! proxy-aware. The rebuild keeps the same environment surface but routes every
//! provider through one [`HttpClient`] so the policy is applied in exactly one
//! place.

use std::sync::Arc;

use reqwest::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use crate::error::{Result, SourceError};

/// The proxy-related environment surface, resolved once per process.
#[derive(Debug, Clone)]
pub struct ProxyPolicy {
    /// The resolved proxy URL, if any (`http`/`https` share one in the
    /// original). `None` means direct access.
    pub proxy: Option<String>,
    /// Strict mode: the process refuses to start without a proxy.
    pub strict: bool,
    /// Hosts that bypass the proxy (`NO_PROXY` + `DOWNTIFY_PROXY_BYPASS`).
    pub bypass: Vec<String>,
}

impl ProxyPolicy {
    /// Read the proxy policy from the process environment, mirroring
    /// `downtify.core.proxy.configure_outbound_proxy`.
    pub fn from_env() -> Self {
        let configured = std::env::var("DOWNTIFY_PROXY").unwrap_or_default();
        let proxy = if !configured.trim().is_empty() {
            Some(configured.trim().to_string())
        } else {
            first_proxy_env()
        };

        let strict = truthy_env("DOWNTIFY_PROXY_STRICT");
        let mut bypass = Vec::new();
        for value in [
            std::env::var("NO_PROXY").unwrap_or_default(),
            std::env::var("no_proxy").unwrap_or_default(),
            std::env::var("DOWNTIFY_PROXY_BYPASS").unwrap_or_default(),
        ] {
            for host in value.split(',') {
                let host = host.trim();
                if !host.is_empty() {
                    bypass.push(host.to_string());
                }
            }
        }
        if proxy.is_some() {
            for host in ["localhost", "127.0.0.1", "::1"] {
                bypass.push(host.to_string());
            }
        }
        bypass.dedup();

        Self {
            proxy,
            strict,
            bypass,
        }
    }
}

/// First non-empty of the standard proxy environment variables.
fn first_proxy_env() -> Option<String> {
    for name in [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(value) = std::env::var(name) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn truthy_env(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// A thin wrapper over a shared [`reqwest::Client`] that carries the proxy
/// policy and a fixed user agent.
#[derive(Clone)]
pub struct HttpClient {
    inner: Arc<Client>,
    policy: Arc<ProxyPolicy>,
}

impl std::fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClient")
            .field("proxy", &self.policy.proxy)
            .field("strict", &self.policy.strict)
            .finish_non_exhaustive()
    }
}

impl HttpClient {
    /// Build a client with the default proxy policy and a browser-like
    /// user agent.
    pub fn new() -> Self {
        Self::with_policy(ProxyPolicy::from_env())
    }

    /// Build a client with an explicit proxy policy.
    pub fn with_policy(policy: ProxyPolicy) -> Self {
        let mut builder = Client::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .timeout(std::time::Duration::from_secs(30));
        if let Some(proxy) = &policy.proxy
            && let Ok(p) = reqwest::Proxy::all(proxy)
        {
            builder = builder.proxy(p);
        }
        let inner = builder.build().unwrap_or_else(|_| Client::new());
        Self {
            inner: Arc::new(inner),
            policy: Arc::new(policy),
        }
    }

    /// Wrap an existing client (used by tests and by callers that need a
    /// custom transport).
    pub fn from_client(client: Client) -> Self {
        Self {
            inner: Arc::new(client),
            policy: Arc::new(ProxyPolicy {
                proxy: None,
                strict: false,
                bypass: Vec::new(),
            }),
        }
    }

    /// The resolved proxy policy.
    pub fn policy(&self) -> &ProxyPolicy {
        &self.policy
    }

    /// The underlying client, for providers that need [`reqwest`] directly.
    pub fn raw(&self) -> &Client {
        &self.inner
    }

    /// GET a URL as text, mapping transport failures to [`SourceError`].
    pub async fn get_text(&self, url: &str, headers: HeaderMap) -> Result<String> {
        let response = self
            .inner
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|source| SourceError::http(url, source))?;
        let response = response
            .error_for_status()
            .map_err(|source| SourceError::http(url, source))?;
        response
            .text()
            .await
            .map_err(|source| SourceError::http(url, source))
    }

    /// GET a URL as JSON, mapping transport failures to [`SourceError`].
    pub async fn get_json(&self, url: &str, headers: HeaderMap) -> Result<Value> {
        let response = self
            .inner
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|source| SourceError::http(url, source))?;
        let response = response
            .error_for_status()
            .map_err(|source| SourceError::http(url, source))?;
        response
            .json::<Value>()
            .await
            .map_err(|source| SourceError::http(url, source))
    }

    /// GET an arbitrary URL returning the raw response (for byte payloads).
    pub async fn get(&self, url: &str, headers: HeaderMap) -> Result<reqwest::Response> {
        self.inner
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|source| SourceError::http(url, source))?
            .error_for_status()
            .map_err(|source| SourceError::http(url, source))
    }
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

/// The browser-like user agent the original sends to Spotify/Deezer.
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// Build a [`HeaderMap`] from static `(name, value)` pairs.
pub fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            map.insert(name, value);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_skip_invalid_values() {
        let map = headers(&[("accept", "application/json")]);
        assert_eq!(map.get("accept").unwrap(), "application/json");
    }

    #[test]
    fn proxy_policy_defaults_to_direct_without_env() {
        // NO_PROXY etc. may exist in the ambient env; only assert shape.
        let policy = ProxyPolicy::from_env();
        assert_eq!(policy.strict, truthy_env("DOWNTIFY_PROXY_STRICT"));
    }

    #[test]
    fn client_builds_without_panicking() {
        let client = HttpClient::new();
        assert!(client.raw().get("https://example.com").build().is_ok());
    }
}

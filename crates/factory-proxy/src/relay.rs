//! Reusable Coordinator upstream relay and provider API-key validation helpers.
//!
//! All outbound calls enforce `reqwest::redirect::Policy::none()`, strict endpoint allowlists,
//! hop-by-hop and credential header stripping, and raw-secret redaction in error messages.
use crate::{
    metering::Provider,
    server::{
        DEFAULT_ANTHROPIC_UPSTREAM, DEFAULT_OPENAI_UPSTREAM, ProxyError, allowed_endpoint, error,
        forwardable,
    },
};
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::Response,
};
use factory_core::AgentCli;
use std::{fmt, time::Duration};

pub const DEFAULT_GEMINI_UPSTREAM: &str = "https://generativelanguage.googleapis.com";
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ERROR_DETAIL_CHARS: usize = 200;

/// Target provider credentials and optional custom base URL for Coordinator-side relaying.
#[derive(Clone)]
pub struct RelayTarget {
    pub provider: AgentCli,
    pub api_key: String,
    pub custom_base_url: Option<String>,
}

impl fmt::Debug for RelayTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayTarget")
            .field("provider", &self.provider)
            .field("api_key", &"[REDACTED]")
            .field("custom_base_url", &self.custom_base_url)
            .finish()
    }
}

/// Build an HTTP client safe for relaying provider requests.
///
/// Always configures `redirect::Policy::none()` so upstream 3xx responses can never cause
/// real provider credentials to be forwarded to an untrusted host.
pub fn build_relay_client() -> Result<reqwest::Client, ProxyError> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(ProxyError::Client)
}

/// Validate a custom upstream base URL.
///
/// Permits only `https://...` or loopback cleartext (`http://127.0.0.1...`, `http://localhost...`,
/// `http://[::1]...`). Rejects embedded credentials, query strings, fragments, control characters,
/// and arbitrary off-host cleartext HTTP URLs.
pub fn validate_upstream_url(raw: &str) -> Result<String, ProxyError> {
    if raw.is_empty() || raw != raw.trim() || raw.chars().any(char::is_control) {
        return Err(ProxyError::InvalidUpstream(
            "upstream URL must be non-empty without surrounding whitespace or control characters"
                .into(),
        ));
    }
    let parsed = reqwest::Url::parse(raw)
        .map_err(|_| ProxyError::InvalidUpstream("malformed upstream URL".into()))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ProxyError::InvalidUpstream(
            "upstream URL must not contain credentials".into(),
        ));
    }
    // Reject empty-userinfo `@` authorities like `https://@example.com` as well.
    if let Some(after_scheme) = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
    {
        let authority = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.contains('@') {
            return Err(ProxyError::InvalidUpstream(
                "upstream URL must not contain credentials".into(),
            ));
        }
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ProxyError::InvalidUpstream(
            "upstream base URL must not contain a query string or fragment".into(),
        ));
    }
    match parsed.scheme() {
        "https" => {
            if parsed.host_str().is_none() {
                return Err(ProxyError::InvalidUpstream(
                    "https upstream URL must include a host".into(),
                ));
            }
        }
        "http" => {
            let is_loopback = parsed.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
            });
            if !is_loopback {
                return Err(ProxyError::InvalidUpstream(
                    "cleartext http upstream URL is only permitted for localhost or 127.0.0.1"
                        .into(),
                ));
            }
        }
        _ => {
            return Err(ProxyError::InvalidUpstream(
                "upstream URL scheme must be https or loopback http".into(),
            ));
        }
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

/// Strict upstream endpoint allowlist shared by Coordinator relay routes.
pub fn allowed_agent_endpoint(provider: AgentCli, method: &Method, path: &str) -> bool {
    match provider {
        AgentCli::Codex => allowed_endpoint(Provider::OpenAi, method, path),
        AgentCli::Claude => allowed_endpoint(Provider::Anthropic, method, path),
        AgentCli::Antigravity => allowed_gemini_endpoint(method, path),
    }
}

fn allowed_gemini_endpoint(method: &Method, path: &str) -> bool {
    let Some(rest) = path
        .strip_prefix("v1beta/models")
        .or_else(|| path.strip_prefix("v1/models"))
    else {
        return false;
    };
    if rest.is_empty() {
        return *method == Method::GET;
    }
    let Some(segment) = rest.strip_prefix('/') else {
        return false;
    };
    if segment.is_empty() || segment.contains('/') {
        return false;
    }
    if *method == Method::GET {
        return is_safe_model_token(segment);
    }
    if *method == Method::POST {
        let Some((model, action)) = segment.split_once(':') else {
            return false;
        };
        return is_safe_model_token(model)
            && !action.is_empty()
            && action
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    false
}

fn is_safe_model_token(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('.')
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn default_upstream_for(provider: AgentCli) -> &'static str {
    match provider {
        AgentCli::Codex => DEFAULT_OPENAI_UPSTREAM,
        AgentCli::Claude => DEFAULT_ANTHROPIC_UPSTREAM,
        AgentCli::Antigravity => DEFAULT_GEMINI_UPSTREAM,
    }
}

fn provider_display_name(provider: AgentCli) -> &'static str {
    match provider {
        AgentCli::Codex => "OpenAI",
        AgentCli::Claude => "Anthropic",
        AgentCli::Antigravity => "Gemini",
    }
}

fn collect_connection_headers(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_safe_response_header(name: &HeaderName, connection_headers: &[String]) -> bool {
    let n = name.as_str();
    forwardable(name)
        && !matches!(
            n,
            "set-cookie" | "authorization" | "x-api-key" | "x-goog-api-key"
        )
        && !connection_headers.iter().any(|c| c == n)
}

fn inject_provider_auth(
    provider: AgentCli,
    api_key: &str,
    headers: &mut HeaderMap,
) -> Result<(), &'static str> {
    if api_key.is_empty() {
        return Err("upstream key is empty");
    }
    let (name, raw_value) = match provider {
        AgentCli::Codex => (header::AUTHORIZATION, format!("Bearer {api_key}")),
        AgentCli::Claude => (HeaderName::from_static("x-api-key"), api_key.to_owned()),
        AgentCli::Antigravity => (
            HeaderName::from_static("x-goog-api-key"),
            api_key.to_owned(),
        ),
    };
    let mut auth_value =
        HeaderValue::from_str(&raw_value).map_err(|_| "upstream key is not a valid header")?;
    auth_value.set_sensitive(true);
    headers.insert(name, auth_value);
    if provider == AgentCli::Claude && !headers.contains_key("anthropic-version") {
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(DEFAULT_ANTHROPIC_VERSION),
        );
    }
    Ok(())
}

/// Relay an authorized worker inference request to the target upstream provider and stream the
/// response back without buffering SSE bodies.
///
/// Callers MUST construct `client` via [`build_relay_client`] so `redirect::Policy::none()` is
/// enforced and upstream redirects can never exfiltrate `target.api_key`.
pub async fn relay_provider_request(
    client: &reqwest::Client,
    target: &RelayTarget,
    method: Method,
    sub_path: &str,
    query: Option<&str>,
    incoming_headers: &HeaderMap,
    body: Bytes,
) -> Response {
    let normalized = sub_path.strip_prefix('/').unwrap_or(sub_path);
    let lower = normalized.to_ascii_lowercase();
    if lower.split('/').any(|s| s == "..")
        || lower.contains("%2e")
        || lower.contains('\\')
        || normalized.contains('?')
        || normalized.contains('#')
        || normalized.chars().any(char::is_control)
    {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid path",
        );
    }
    if let Some(q) = query
        && (q.contains('#') || q.chars().any(char::is_control))
    {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid query string",
        );
    }
    if !allowed_agent_endpoint(target.provider, &method, normalized) {
        return error(
            StatusCode::FORBIDDEN,
            "permission_error",
            "endpoint not allowed through the factory relay",
        );
    }
    let base_url = match &target.custom_base_url {
        Some(custom) => match validate_upstream_url(custom) {
            Ok(valid) => valid,
            Err(_) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid custom upstream base URL",
                );
            }
        },
        None => default_upstream_for(target.provider).to_owned(),
    };
    let mut url = format!("{base_url}/{normalized}");
    if let Some(q) = query.map(|q| q.strip_prefix('?').unwrap_or(q))
        && !q.is_empty()
    {
        url.push('?');
        url.push_str(q);
    }

    let incoming_conn = collect_connection_headers(incoming_headers);
    let mut out_headers = HeaderMap::new();
    for (name, value) in incoming_headers {
        let n = name.as_str();
        if forwardable(name)
            && !matches!(
                n,
                "authorization" | "x-api-key" | "x-goog-api-key" | "accept-encoding" | "cookie"
            )
            && !incoming_conn.iter().any(|c| c == n)
        {
            out_headers.append(name.clone(), value.clone());
        }
    }
    if let Err(msg) = inject_provider_auth(target.provider, &target.api_key, &mut out_headers) {
        return error(StatusCode::SERVICE_UNAVAILABLE, "proxy_error", msg);
    }

    let upstream_resp = match client
        .request(method, &url)
        .headers(out_headers)
        .body(body)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(e) => {
            tracing::warn!(
                error = %e.without_url(),
                provider = ?target.provider,
                "relay upstream request failed"
            );
            return error(
                StatusCode::BAD_GATEWAY,
                "proxy_error",
                "upstream request failed",
            );
        }
    };

    let status = upstream_resp.status();
    let resp_conn = collect_connection_headers(upstream_resp.headers());
    let mut resp_headers = HeaderMap::new();
    for (name, value) in upstream_resp.headers() {
        if is_safe_response_header(name, &resp_conn) {
            resp_headers.append(name.clone(), value.clone());
        }
    }

    let body = Body::from_stream(upstream_resp.bytes_stream());
    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    *resp.headers_mut() = resp_headers;
    resp
}

fn sanitize_error_text(raw: &str, secret: &str) -> String {
    let scrubbed = if secret.is_empty() {
        raw.to_owned()
    } else {
        raw.replace(secret, "[REDACTED]")
    };
    let clean: String = scrubbed
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if trimmed.chars().count() > MAX_ERROR_DETAIL_CHARS {
        let truncated: String = trimmed.chars().take(MAX_ERROR_DETAIL_CHARS).collect();
        format!("{truncated}...")
    } else {
        trimmed.to_owned()
    }
}

/// Validate a provider API key with a lightweight `GET` models check (`10s` timeout).
///
/// Callers MUST construct `client` via [`build_relay_client`] so `redirect::Policy::none()` is
/// enforced. Returns `Ok(Some(summary))` on 2xx or `Err(sanitized_message)` on failure, never
/// including the raw API key in any error message.
pub async fn validate_provider_api_key(
    client: &reqwest::Client,
    provider: AgentCli,
    api_key: &str,
    custom_base_url: Option<&str>,
) -> Result<Option<String>, String> {
    if api_key.trim().is_empty() {
        return Err("API key must not be empty".into());
    }
    let base_url = match custom_base_url {
        Some(custom) => validate_upstream_url(custom)
            .map_err(|e| sanitize_error_text(&e.to_string(), api_key))?,
        None => default_upstream_for(provider).to_owned(),
    };
    let models_path = match provider {
        AgentCli::Codex | AgentCli::Claude => "v1/models",
        AgentCli::Antigravity => "v1beta/models",
    };
    let url = format!("{base_url}/{models_path}");

    let mut headers = HeaderMap::new();
    inject_provider_auth(provider, api_key, &mut headers)
        .map_err(|msg| sanitize_error_text(msg, api_key))?;

    let provider_name = provider_display_name(provider);
    let resp = client
        .get(&url)
        .headers(headers)
        .timeout(VALIDATION_TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("{provider_name} API key validation timed out")
            } else {
                let detail = sanitize_error_text(&e.without_url().to_string(), api_key);
                format!("Failed to reach {provider_name} API: {detail}")
            }
        })?;

    let status = resp.status();
    if status.is_success() {
        return Ok(Some(format!("Valid {provider_name} API key")));
    }
    if status.is_redirection() {
        return Err(format!(
            "{provider_name} returned unexpected redirect (HTTP {})",
            status.as_u16()
        ));
    }
    let body_message = resp
        .bytes()
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| {
            v.get("error")
                .and_then(|e| {
                    e.get("message")
                        .and_then(|m| m.as_str())
                        .or_else(|| e.as_str())
                })
                .or_else(|| v.get("message").and_then(|m| m.as_str()))
                .map(|m| sanitize_error_text(m, api_key))
        })
        .filter(|m| !m.is_empty());

    let code = status.as_u16();
    let prefix = match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            format!("{provider_name} rejected the API key (HTTP {code})")
        }
        StatusCode::TOO_MANY_REQUESTS => {
            format!("{provider_name} rate-limited API key validation (HTTP {code})")
        }
        _ => format!("{provider_name} API returned HTTP {code}"),
    };
    match body_message {
        Some(detail) => Err(format!("{prefix}: {detail}")),
        None => Err(prefix),
    }
}

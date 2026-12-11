//! Host-side LLM + MCP gateway: sandboxes hold only a per-run nonce, never real keys.
use crate::{
    mcp::{McpToolHandler, ToolScope, handle_rpc},
    metering::{PricingTable, Provider, TurnUsage, extract_model, extract_usage},
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use factory_core::{
    AgentCli, BudgetPolicy, CliTokenUsage, FactoryConfig, ProxyHandle, RateLimitSnapshot,
    SandboxNetwork, UsageMetrics, Uuid, cli_reasoning_effort, provider_quota_error,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::oneshot, task::JoinHandle};

pub const DEFAULT_OPENAI_UPSTREAM: &str = "https://api.openai.com";
pub const DEFAULT_ANTHROPIC_UPSTREAM: &str = "https://api.anthropic.com";
/// Default USD held per in-flight inference request while a budget cap is set.
pub const DEFAULT_MIN_REQUEST_RESERVE_USD: f64 = 0.05;
const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;
const MAX_SSE_LINE: usize = 4 * 1024 * 1024;

pub type RateLimitHook =
    Arc<dyn Fn(Provider, Option<&str>, Option<RateLimitSnapshot>, bool) + Send + Sync>;
pub type UsageHook = Arc<dyn Fn(&TurnUsage) + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("binding proxy: {0}")]
    Bind(#[from] std::io::Error),
    #[error("building upstream client: {0}")]
    Client(#[from] reqwest::Error),
    #[error("invalid upstream URL: {0}")]
    InvalidUpstream(String),
    #[error(transparent)]
    Scope(#[from] crate::mcp::ScopeError),
}

/// Runtime proxy settings. Real upstream keys live only here, on the host.
pub struct ProxyConfigRuntime {
    pub bind_addr: SocketAddr,
    pub openai_upstream: String,
    pub anthropic_upstream: String,
    pub openai_api_key: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub budget: BudgetPolicy,
    /// Conservative spend reserved per in-flight request under a budget cap (capped by what
    /// remains). Kept as spend when a stream ends without reporting usage.
    pub min_request_reserve_usd: f64,
    pub pricing: PricingTable,
    pub tool_scope: ToolScope,
    pub tools: Vec<Arc<dyn McpToolHandler>>,
    pub usage_hook: Option<UsageHook>,
    pub rate_limit_hook: Option<RateLimitHook>,
}

impl ProxyConfigRuntime {
    /// No keys, no budget cap, no MCP tools.
    pub fn new(bind_addr: SocketAddr) -> Self {
        Self {
            bind_addr,
            openai_upstream: DEFAULT_OPENAI_UPSTREAM.into(),
            anthropic_upstream: DEFAULT_ANTHROPIC_UPSTREAM.into(),
            openai_api_key: None,
            anthropic_api_key: None,
            budget: BudgetPolicy::default(),
            min_request_reserve_usd: DEFAULT_MIN_REQUEST_RESERVE_USD,
            pricing: PricingTable::default(),
            tool_scope: ToolScope::deny_all(),
            tools: Vec::new(),
            usage_hook: None,
            rate_limit_hook: None,
        }
    }

    /// From `[proxy]` config plus the host's `OPENAI_API_KEY` / `ANTHROPIC_API_KEY`.
    pub fn from_config(config: &FactoryConfig, budget: BudgetPolicy) -> Self {
        let key = |k: &str| {
            if config.accounts.is_empty() {
                std::env::var(k).ok().filter(|v| !v.is_empty())
            } else {
                None
            }
        };
        Self {
            openai_api_key: key("OPENAI_API_KEY"),
            anthropic_api_key: key("ANTHROPIC_API_KEY"),
            budget,
            pricing: PricingTable::from_config(&config.pricing),
            ..Self::new(config.proxy.bind)
        }
    }
}

struct ProxyState {
    nonce: String,
    client: reqwest::Client,
    openai_upstream: String,
    anthropic_upstream: String,
    openai_api_key: Option<String>,
    anthropic_api_key: Option<String>,
    budget: BudgetPolicy,
    min_reserve_usd: f64,
    pricing: PricingTable,
    tool_scope: ToolScope,
    tools: Vec<Arc<dyn McpToolHandler>>,
    usage_hook: Option<UsageHook>,
    rate_limit_hook: Option<RateLimitHook>,
    ledger: Mutex<Ledger>,
    sessions: Mutex<BTreeMap<String, Arc<SessionState>>>,
}

struct SessionState {
    account_id: Option<String>,
    provider: Provider,
    allow_mcp: bool,
    api_key: String,
    upstream_override: Option<String>,
    meter: Mutex<Ledger>,
    quota_limited: AtomicBool,
}

/// Settled spend plus USD held by in-flight requests, updated under one lock.
#[derive(Default)]
struct Ledger {
    settled: UsageMetrics,
    reserved: f64,
    last_model: Option<String>,
    last_effort: Option<String>,
}

impl Ledger {
    fn record(&mut self, model: &str, effort: Option<&str>, usage: UsageMetrics) {
        self.settled.cost_usd += usage.cost_usd;
        self.settled.input_tokens += usage.input_tokens;
        self.settled.cached_input_tokens += usage.cached_input_tokens;
        self.settled.output_tokens += usage.output_tokens;
        if model != "unmetered" {
            self.last_model = (!matches!(model, "" | "unknown")).then(|| model.to_owned());
            self.last_effort = effort.map(str::to_owned);
        }
    }
}

/// USD held for one in-flight request. Dropping it without `settle`/`release` keeps the hold as
/// spend, so an unmetered response (dropped stream, missing usage) cannot bypass the cap.
struct Reservation {
    state: Arc<ProxyState>,
    provider: Provider,
    amount: f64,
    done: bool,
    session: Option<Arc<SessionState>>,
}

impl Reservation {
    /// Replace the hold with the metered cost (at least the hold when `floor`).
    fn settle(
        mut self,
        model: &str,
        resolved_model: Option<&str>,
        effort: Option<&str>,
        tokens: &CliTokenUsage,
        floor: bool,
    ) {
        self.done = true;
        let mut usage = self.state.pricing.cli_usage(model, tokens);
        if floor {
            usage.cost_usd = usage.cost_usd.max(self.amount);
        }
        self.apply(model, resolved_model.unwrap_or(model), effort, usage);
    }
    fn apply(&self, model: &str, resolved_model: &str, effort: Option<&str>, usage: UsageMetrics) {
        if let Some(session) = &self.session {
            session
                .meter
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record(resolved_model, effort, usage);
        }
        self.state.apply(
            self.provider,
            model,
            resolved_model,
            effort,
            usage,
            self.amount,
        );
    }
    fn mark_quota_limit(&self) {
        if let Some(session) = &self.session {
            session.quota_limited.store(true, Ordering::Relaxed);
        }
    }
    /// Nothing billable happened (transport error, non-metered response).
    fn release(mut self) {
        self.done = true;
        self.state.unreserve(self.amount);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.done && self.amount > 0.0 {
            tracing::warn!(
                usd = self.amount,
                "upstream usage missing; charging reservation"
            );
            self.apply(
                "unmetered",
                "unmetered",
                None,
                UsageMetrics {
                    cost_usd: self.amount,
                    ..Default::default()
                },
            );
        }
    }
}

impl ProxyState {
    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn usage(&self) -> UsageMetrics {
        self.ledger().settled
    }

    /// Atomically check the cap against settled + in-flight spend and hold this request's share.
    /// The last request below the cap may reserve only what remains, so concurrent requests can
    /// never collectively pass the cap.
    fn reserve(
        self: &Arc<Self>,
        provider: Provider,
        inference: bool,
        session: Option<Arc<SessionState>>,
    ) -> Option<Reservation> {
        let mut l = self.ledger();
        let committed = l.settled.cost_usd + l.reserved;
        if !self.budget.allows_turn(committed) {
            return None;
        }
        let amount = match self.budget.max_budget_usd {
            Some(cap) if inference => self.min_reserve_usd.max(0.0).min(cap - committed),
            _ => 0.0,
        };
        l.reserved += amount;
        Some(Reservation {
            state: self.clone(),
            provider,
            amount,
            done: false,
            session,
        })
    }

    fn unreserve(&self, amount: f64) {
        let mut l = self.ledger();
        l.reserved = (l.reserved - amount).max(0.0);
    }

    fn apply(
        &self,
        provider: Provider,
        model: &str,
        resolved_model: &str,
        effort: Option<&str>,
        turn: UsageMetrics,
        held: f64,
    ) {
        {
            let mut l = self.ledger();
            l.reserved = (l.reserved - held).max(0.0);
            l.record(resolved_model, effort, turn);
        }
        if let Some(hook) = &self.usage_hook {
            hook(&TurnUsage {
                provider,
                model: model.to_owned(),
                usage: turn,
            });
        }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<SessionState>>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn authorize(&self, headers: &HeaderMap) -> Option<Option<Arc<SessionState>>> {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let api_key = headers.get("x-api-key").and_then(|v| v.to_str().ok());
        let tokens = || [bearer, api_key].into_iter().flatten();
        if tokens().any(|t| constant_time_eq(t.as_bytes(), self.nonce.as_bytes())) {
            return Some(None);
        }
        self.sessions().iter().find_map(|(nonce, session)| {
            tokens()
                .any(|t| constant_time_eq(t.as_bytes(), nonce.as_bytes()))
                .then(|| Some(session.clone()))
        })
    }
}

/// Length-revealing, content-constant-time comparison (the nonce length is public).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && std::hint::black_box(a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y))) == 0
}

pub(crate) fn error(status: StatusCode, kind: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"type": kind, "message": message}})),
    )
        .into_response()
}

const HOP_BY_HOP: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

pub(crate) fn forwardable(name: &HeaderName) -> bool {
    !HOP_BY_HOP.contains(&name.as_str())
}

/// Accumulates usage from SSE `data:` lines; records once when the stream is dropped
/// (completed or client disconnect).
struct SseMeter {
    reservation: Option<Reservation>,
    model: Option<String>,
    resolved_model: Option<String>,
    effort: Option<String>,
    line: Vec<u8>,
    usage: Option<CliTokenUsage>,
    /// Saw the provider's end-of-stream event, so `usage` is final.
    complete: bool,
}

impl SseMeter {
    fn feed(&mut self, chunk: &[u8]) {
        for &b in chunk {
            if b != b'\n' {
                if self.line.len() < MAX_SSE_LINE {
                    self.line.push(b);
                }
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let Some(data) = line.strip_prefix(b"data:").map(<[u8]>::trim_ascii) else {
                continue;
            };
            if data == b"[DONE]" {
                self.complete = true;
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(data) else {
                continue;
            };
            if let Some(reservation) = &self.reservation
                && (provider_quota_error(&v["error"])
                    || provider_quota_error(&v["response"]["error"]))
            {
                reservation.mark_quota_limit();
            }
            if matches!(
                v["type"].as_str(),
                Some(
                    "message_stop"
                        | "response.completed"
                        | "response.incomplete"
                        | "response.failed"
                )
            ) {
                self.complete = true;
            }
            if let Some(model) = extract_model(&v) {
                self.model.get_or_insert_with(|| model.clone());
                self.resolved_model = Some(model);
            }
            if let Some(effort) = cli_reasoning_effort(&v["response"]) {
                self.effort = Some(effort);
            }
            if let Some(tokens) = extract_usage(&v) {
                // Anthropic reports input at message_start and cumulative output at message_delta.
                let usage = self.usage.get_or_insert_default();
                usage.input_tokens = usage.input_tokens.max(tokens.input_tokens);
                usage.cached_input_tokens =
                    usage.cached_input_tokens.max(tokens.cached_input_tokens);
                usage.cache_creation_input_tokens = usage
                    .cache_creation_input_tokens
                    .max(tokens.cache_creation_input_tokens);
                usage.cache_creation_1h_input_tokens = usage
                    .cache_creation_1h_input_tokens
                    .max(tokens.cache_creation_1h_input_tokens);
                usage.cache_creation_12h_input_tokens = usage
                    .cache_creation_12h_input_tokens
                    .max(tokens.cache_creation_12h_input_tokens);
                usage.output_tokens = usage.output_tokens.max(tokens.output_tokens);
            }
        }
    }
}

impl Drop for SseMeter {
    fn drop(&mut self) {
        // Without usage the reservation drops unsettled and is kept as spend; a stream cut short
        // after partial usage is charged at least the reservation.
        if let (Some(r), Some(tokens)) = (self.reservation.take(), self.usage) {
            r.settle(
                self.model.as_deref().unwrap_or("unknown"),
                self.resolved_model.as_deref(),
                self.effort.as_deref(),
                &tokens,
                !self.complete,
            );
        }
    }
}

/// Exact upstream endpoints the host key may be attached to. Everything else (files, batches,
/// fine-tuning, admin, deletes) is refused before credentials are added.
pub(crate) fn allowed_endpoint(provider: Provider, method: &Method, path: &str) -> bool {
    let post = *method == Method::POST;
    let get = *method == Method::GET;
    match provider {
        Provider::OpenAi => match path {
            "v1/responses" | "v1/chat/completions" | "v1/completions" | "v1/embeddings" => post,
            "v1/models" => get,
            _ => false,
        },
        Provider::Anthropic => match path {
            "v1/messages" | "v1/messages/count_tokens" => post,
            "v1/models" => get,
            _ => false,
        },
    }
}

/// Streaming chat completions only report usage when asked; always ask so metering works.
fn force_stream_usage(body: Bytes) -> Bytes {
    let Ok(Value::Object(mut v)) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    if v.get("stream") != Some(&Value::Bool(true)) {
        return body;
    }
    let opts = v
        .entry("stream_options")
        .or_insert_with(|| Value::Object(Default::default()));
    match opts {
        Value::Object(o) if o.get("include_usage") == Some(&Value::Bool(true)) => return body,
        Value::Object(o) => {
            o.insert("include_usage".into(), Value::Bool(true));
        }
        other => *other = json!({"include_usage": true}),
    }
    serde_json::to_vec(&v).map(Bytes::from).unwrap_or(body)
}

async fn forward(
    state: Arc<ProxyState>,
    provider: Provider,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(session) = state.authorize(&headers) else {
        return error(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "invalid proxy nonce",
        );
    };
    let (prefix, upstream, key) = match provider {
        Provider::OpenAi => ("/openai/", &state.openai_upstream, &state.openai_api_key),
        Provider::Anthropic => (
            "/anthropic/",
            &state.anthropic_upstream,
            &state.anthropic_api_key,
        ),
    };
    let (upstream, key) = match &session {
        Some(session) if session.provider == provider => (
            session
                .upstream_override
                .as_deref()
                .unwrap_or(upstream.as_str()),
            Some(&session.api_key),
        ),
        Some(_) => (upstream.as_str(), None),
        None => (upstream.as_str(), key.as_ref()),
    };
    let Some(key) = key else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "proxy_error",
            "upstream key not configured on host",
        );
    };
    let path = uri.path().strip_prefix(prefix).unwrap_or_default();
    let lower = path.to_ascii_lowercase();
    if lower.split('/').any(|s| s == "..") || lower.contains("%2e") || lower.contains('\\') {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid path",
        );
    }
    if !allowed_endpoint(provider, &method, path) {
        return error(
            StatusCode::FORBIDDEN,
            "permission_error",
            "endpoint not allowed through the factory proxy",
        );
    }
    let Some(reservation) = state.reserve(provider, method == Method::POST, session.clone()) else {
        return error(
            StatusCode::PAYMENT_REQUIRED,
            "budget_exceeded",
            "run budget exhausted",
        );
    };
    let body = if provider == Provider::OpenAi && path == "v1/chat/completions" {
        force_stream_usage(body)
    } else {
        body
    };
    let mut url = format!("{}/{path}", upstream.trim_end_matches('/'));
    if let Some(q) = uri.query() {
        url.push('?');
        url.push_str(q);
    }

    let mut out_headers = HeaderMap::new();
    for (name, value) in &headers {
        let n = name.as_str();
        if forwardable(name)
            && !matches!(
                n,
                "authorization" | "x-api-key" | "x-goog-api-key" | "accept-encoding" | "cookie"
            )
        {
            out_headers.append(name.clone(), value.clone());
        }
    }
    let auth = match provider {
        Provider::OpenAi => (header::AUTHORIZATION, format!("Bearer {key}")),
        Provider::Anthropic => (HeaderName::from_static("x-api-key"), key.clone()),
    };
    let Ok(mut auth_value) = HeaderValue::from_str(&auth.1) else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "proxy_error",
            "upstream key is not a valid header",
        );
    };
    auth_value.set_sensitive(true);
    out_headers.insert(auth.0, auth_value);

    let (request_model, request_effort) = serde_json::from_slice::<Value>(&body)
        .map(|request| (extract_model(&request), cli_reasoning_effort(&request)))
        .unwrap_or_default();
    let upstream_resp = match state
        .client
        .request(method, &url)
        .headers(out_headers)
        .body(body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e.without_url(), "upstream request failed");
            reservation.release();
            return error(
                StatusCode::BAD_GATEWAY,
                "proxy_error",
                "upstream request failed",
            );
        }
    };

    let status = upstream_resp.status();
    let quota_limited = status == StatusCode::TOO_MANY_REQUESTS;
    if let Some(hook) = &state.rate_limit_hook {
        let limits = crate::rate_limits::snapshot(provider, upstream_resp.headers());
        if limits.is_some() || quota_limited {
            hook(
                provider,
                session.as_ref().and_then(|s| s.account_id.as_deref()),
                limits,
                quota_limited,
            );
        }
    }
    if quota_limited {
        reservation.mark_quota_limit();
    }
    let mut resp_headers = HeaderMap::new();
    for (name, value) in upstream_resp.headers() {
        if forwardable(name) {
            resp_headers.append(name.clone(), value.clone());
        }
    }
    let is_sse = resp_headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("text/event-stream"));

    let body = if is_sse {
        let mut meter = SseMeter {
            reservation: Some(reservation),
            model: request_model,
            resolved_model: None,
            effort: request_effort,
            line: Vec::new(),
            usage: None,
            complete: false,
        };
        Body::from_stream(upstream_resp.bytes_stream().map(move |chunk| {
            if let Ok(c) = &chunk {
                meter.feed(c);
            }
            chunk
        }))
    } else {
        // A dropped body keeps the reservation as spend: the upstream may already have billed.
        let bytes = match upstream_resp.bytes().await {
            Ok(b) => b,
            Err(_) => {
                return error(
                    StatusCode::BAD_GATEWAY,
                    "proxy_error",
                    "upstream body failed",
                );
            }
        };
        let parsed = serde_json::from_slice::<Value>(&bytes).ok();
        if !status.is_success()
            && parsed
                .as_ref()
                .is_some_and(|v| provider_quota_error(&v["error"]))
        {
            reservation.mark_quota_limit();
        }
        match parsed.as_ref().and_then(extract_usage) {
            Some(tokens) => {
                let resolved_model = parsed.as_ref().and_then(extract_model);
                let effort = parsed
                    .as_ref()
                    .and_then(cli_reasoning_effort)
                    .or(request_effort);
                reservation.settle(
                    request_model
                        .as_deref()
                        .or(resolved_model.as_deref())
                        .unwrap_or("unknown"),
                    resolved_model.as_deref(),
                    effort.as_deref(),
                    &tokens,
                    false,
                );
            }
            // Complete non-streaming bodies without usage (errors, model lists) are not billed.
            None => reservation.release(),
        }
        Body::from(bytes)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    *resp.headers_mut() = resp_headers;
    resp
}

async fn openai(
    State(s): State<Arc<ProxyState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    forward(s, Provider::OpenAi, method, uri, headers, body).await
}

async fn anthropic(
    State(s): State<Arc<ProxyState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    forward(s, Provider::Anthropic, method, uri, headers, body).await
}

async fn mcp(State(s): State<Arc<ProxyState>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(session) = s.authorize(&headers) else {
        return error(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "invalid proxy nonce",
        );
    };
    if session.is_some_and(|session| !session.allow_mcp) {
        return error(
            StatusCode::FORBIDDEN,
            "permission_error",
            "MCP disabled for this turn",
        );
    }
    match handle_rpc(&s.tool_scope, &s.tools, &body).await {
        Some(v) => Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// A running proxy. Dropping it stops the server.
pub struct ProxyServer {
    handle: ProxyHandle,
    state: Arc<ProxyState>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

/// One turn's provider credentials and meter, backed by the run-wide reservation ledger.
pub struct ProxySession {
    handle: ProxyHandle,
    proxy: Arc<ProxyState>,
    state: Arc<SessionState>,
}

impl ProxySession {
    pub fn sandbox_env_overrides(&self) -> BTreeMap<String, String> {
        let mut env = proxy_env(&self.handle);
        if !self.state.allow_mcp {
            env.remove("FACTORY_MCP_URL");
        }
        match self.state.provider {
            Provider::OpenAi => {
                env.remove("ANTHROPIC_BASE_URL");
                env.remove("ANTHROPIC_API_KEY");
            }
            Provider::Anthropic => {
                env.remove("OPENAI_BASE_URL");
                env.remove("OPENAI_API_KEY");
            }
        }
        env
    }

    pub fn upstream_override(&self) -> Option<&str> {
        self.state.upstream_override.as_deref()
    }

    pub fn quota_limited(&self) -> bool {
        self.state.quota_limited.load(Ordering::Relaxed)
    }

    pub fn usage(&self) -> UsageMetrics {
        self.state
            .meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .settled
    }

    pub fn last_model(&self) -> Option<String> {
        self.state
            .meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_model
            .clone()
    }

    pub fn last_settings(&self) -> (Option<String>, Option<String>) {
        let ledger = self.state.meter.lock().unwrap_or_else(|e| e.into_inner());
        (ledger.last_model.clone(), ledger.last_effort.clone())
    }
}

impl Drop for ProxySession {
    fn drop(&mut self) {
        self.proxy.sessions().remove(&self.handle.nonce);
    }
}

fn new_nonce() -> String {
    format!("fpx_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

impl ProxyServer {
    pub async fn start(config: ProxyConfigRuntime) -> Result<Self, ProxyError> {
        let nonce = new_nonce();
        // Never follow redirects: a cross-origin hop would carry the host API key.
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let state = Arc::new(ProxyState {
            nonce: nonce.clone(),
            client,
            openai_upstream: config.openai_upstream,
            anthropic_upstream: config.anthropic_upstream,
            openai_api_key: config.openai_api_key,
            anthropic_api_key: config.anthropic_api_key,
            budget: config.budget,
            min_reserve_usd: if config.min_request_reserve_usd.is_finite() {
                config.min_request_reserve_usd
            } else {
                DEFAULT_MIN_REQUEST_RESERVE_USD
            },
            pricing: config.pricing,
            tool_scope: config.tool_scope,
            tools: config.tools,
            usage_hook: config.usage_hook,
            rate_limit_hook: config.rate_limit_hook,
            ledger: Mutex::new(Ledger::default()),
            sessions: Mutex::default(),
        });
        let app = Router::new()
            .route("/openai/{*path}", any(openai))
            .route("/anthropic/{*path}", any(anthropic))
            .route("/mcp", post(mcp))
            .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind(config.bind_addr).await?;
        let listen_addr = listener.local_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async {
                let _ = stopped.await;
            });
            if let Err(e) = server.await {
                tracing::error!(error = %e, "proxy server failed");
            }
        });
        Ok(Self {
            handle: ProxyHandle { listen_addr, nonce },
            state,
            stop: Some(stop),
            task: Some(task),
        })
    }

    pub fn handle(&self) -> ProxyHandle {
        self.handle.clone()
    }

    pub fn usage(&self) -> UsageMetrics {
        self.state.usage()
    }

    pub fn last_model(&self) -> Option<String> {
        self.state.ledger().last_model.clone()
    }

    pub fn last_settings(&self) -> (Option<String>, Option<String>) {
        let ledger = self.state.ledger();
        (ledger.last_model.clone(), ledger.last_effort.clone())
    }

    pub fn open_session(
        &self,
        cli: AgentCli,
        key_env: Option<&str>,
        allow_mcp: bool,
    ) -> Option<ProxySession> {
        self.open_account_session(cli, key_env, allow_mcp, None)
    }

    pub fn open_account_session(
        &self,
        cli: AgentCli,
        key_env: Option<&str>,
        allow_mcp: bool,
        account_id: Option<String>,
    ) -> Option<ProxySession> {
        let prefix = cli.api_key_env()?;
        let key = key_env.unwrap_or(prefix);
        if key != prefix && !key.strip_prefix(prefix).is_some_and(|s| s.starts_with('_')) {
            return None;
        }
        let provider = match cli {
            AgentCli::Codex => Provider::OpenAi,
            AgentCli::Claude => Provider::Anthropic,
            AgentCli::Antigravity => return None,
        };
        Some(self.session(
            provider,
            std::env::var(key).ok().filter(|s| !s.is_empty())?,
            allow_mcp,
            account_id,
        ))
    }

    /// Open a session backed by explicit credentials and an optional validated upstream base URL
    /// override (e.g. a Coordinator relay URL with a short-lived `fpl_<uuid>` lease token).
    pub fn open_session_with_upstream(
        &self,
        provider: Provider,
        account_id: impl Into<String>,
        api_key: String,
        upstream_override: Option<String>,
        allow_mcp: bool,
    ) -> Result<ProxySession, ProxyError> {
        let upstream_override = match upstream_override {
            Some(url) => Some(crate::relay::validate_upstream_url(&url)?),
            None => None,
        };
        let account_id = account_id.into();
        let account_id = (!account_id.is_empty()).then_some(account_id);
        Ok(self.session_with_upstream(provider, api_key, allow_mcp, account_id, upstream_override))
    }

    pub(crate) fn session(
        &self,
        provider: Provider,
        api_key: String,
        allow_mcp: bool,
        account_id: Option<String>,
    ) -> ProxySession {
        self.session_with_upstream(provider, api_key, allow_mcp, account_id, None)
    }

    fn session_with_upstream(
        &self,
        provider: Provider,
        api_key: String,
        allow_mcp: bool,
        account_id: Option<String>,
        upstream_override: Option<String>,
    ) -> ProxySession {
        let handle = ProxyHandle {
            listen_addr: self.handle.listen_addr,
            nonce: new_nonce(),
        };
        let state = Arc::new(SessionState {
            account_id,
            provider,
            allow_mcp,
            api_key,
            upstream_override,
            meter: Mutex::default(),
            quota_limited: AtomicBool::new(false),
        });
        self.state
            .sessions()
            .insert(handle.nonce.clone(), state.clone());
        ProxySession {
            handle,
            proxy: self.state.clone(),
            state,
        }
    }

    /// Network policy restricting a sandbox to this proxy.
    pub fn sandbox_network(&self) -> SandboxNetwork {
        SandboxNetwork::ProxyOnly(self.handle.listen_addr)
    }

    /// Env for the sandbox: base URLs and the nonce only. Never contains real upstream keys.
    pub fn sandbox_env_overrides(&self) -> BTreeMap<String, String> {
        proxy_env(&self.handle)
    }

    pub async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

fn proxy_env(handle: &ProxyHandle) -> BTreeMap<String, String> {
    let base = format!("http://{}", handle.listen_addr);
    let nonce = &handle.nonce;
    BTreeMap::from([
        ("OPENAI_BASE_URL".into(), format!("{base}/openai/v1")),
        ("OPENAI_API_KEY".into(), nonce.clone()),
        ("ANTHROPIC_BASE_URL".into(), format!("{base}/anthropic")),
        ("ANTHROPIC_API_KEY".into(), nonce.clone()),
        ("FACTORY_MCP_URL".into(), format!("{base}/mcp")),
        ("FACTORY_PROXY_NONCE".into(), nonce.clone()),
    ])
}

impl Drop for ProxyServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

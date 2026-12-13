//! Coordinator-hosted OAuth 2.0 subscription flows (PKCE S256 callback, Device Code,
//! Code/URL Paste) and per-instance Managed OAuth Token Refresh broker.
//!
//! Direct OAuth HTTP calls use `AppState::relay_client()` which enforces
//! `reqwest::redirect::Policy::none()`, validate endpoint URLs against HTTPS/loopback,
//! and scrub secrets from errors and logs.
pub(super) mod antigravity;

use crate::{
    ApiError, AppState,
    providers::{
        DEFAULT_PROVIDER_PRIORITY, fingerprint_secret, now_epoch, provider_slug, sanitize_reason,
        validate_instance_id, validate_label,
    },
    routes::worker_thresholds,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use factory_core::{
    AccountKind, AgentCli, CompleteProviderAuthRequest, ProviderAuthFlowSnapshot,
    ProviderAuthFlowStatus, ProviderAuthMethod, ProviderInstanceRecord, ProviderInstanceSummary,
    ProviderSecretPayload, StartProviderAuthRequest, StateStore, Uuid, WorkerAuthJobClaimRequest,
    WorkerAuthJobClaimResponse, WorkerAuthJobCodeResponse, WorkerAuthJobResultRequest,
    WorkerAuthJobUrlRequest, WorkerStatus, base64url_encode, decode_jwt_claims_unverified,
    parse_oauth_callback_input, pkce_code_challenge_s256, valid_worker_id,
};
use factory_proxy::{constant_time_eq, validate_upstream_url};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt,
    path::{Path as StdPath, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{Notify, watch},
};

pub(super) fn refresh_window_sec(provider: AgentCli) -> i64 {
    match provider {
        // The native client attempts renewal in its final five minutes.
        AgentCli::Antigravity => 300,
        AgentCli::Codex | AgentCli::Claude => 180,
    }
}
const RENEWAL_RETRY_SEC: i64 = 300;
const REFRESH_REJECTED: &str = "factory_refresh_rejected";
const RECONNECT_REQUIRED: &str =
    "invalid_grant: OAuth renewal was rejected. Reconnect this account in Settings.";
const FLOW_TTL_SEC: i64 = 15 * 60;
const TERMINAL_RETENTION_SEC: i64 = 15 * 60;
const MAX_CONCURRENT_FLOWS: usize = 64;
const DEFAULT_DEVICE_POLL_INTERVAL_SEC: u64 = 5;
const MAX_DEVICE_POLL_INTERVAL_SEC: u64 = 60;
const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_OAUTH_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_OAUTH_ERROR_CHARS: usize = 300;
const CALLBACK_PATH: &str = "/api/v1/providers/auth/callback";
const CALLBACK_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";

const DEFAULT_CODEX_AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
const DEFAULT_CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const DEFAULT_CODEX_DEVICE_AUTH_URL: &str =
    "https://auth.openai.com/api/accounts/deviceauth/usercode";
const DEFAULT_CODEX_DEVICE_TOKEN_URL: &str =
    "https://auth.openai.com/api/accounts/deviceauth/token";
const DEFAULT_CODEX_DEVICE_CALLBACK_URI: &str = "https://auth.openai.com/deviceauth/callback";
const DEFAULT_CODEX_DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";
const DEFAULT_CODEX_DEVICE_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const DEFAULT_CODEX_RESOURCE: &str = "https://api.openai.com/v1";
const DEFAULT_CODEX_DYNAMIC_SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const DEFAULT_CODEX_SCOPES: &str = "openid profile email offline_access";

const DEFAULT_CLAUDE_AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
const DEFAULT_CLAUDE_TOKEN_URL: &str = "https://console.anthropic.com/v1/oauth/token";
const DEFAULT_CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const DEFAULT_CLAUDE_SCOPES: &str = "org:create_api_key user:profile user:inference";
const DEFAULT_CLAUDE_REDIRECT_URI: &str = "https://console.anthropic.com/oauth/code/callback";

const DEFAULT_ANTIGRAVITY_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const DEFAULT_ANTIGRAVITY_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_ANTIGRAVITY_SCOPES: &str =
    "openid email profile https://www.googleapis.com/auth/cloud-platform";
const CLI_LOGIN_URL_TIMEOUT: Duration = Duration::from_secs(15);
const CLI_LOGIN_COMPLETE_TIMEOUT: Duration = Duration::from_secs(30);
const WORKER_AUTH_URL_WAIT: Duration = Duration::from_secs(8);
const MAX_CLI_CREDENTIAL_BYTES: u64 = 256 * 1024;
const MAX_WORKER_EXTRA_ENTRIES: usize = 32;

/// OAuth 2.0 endpoint and client configuration for a single provider.
#[derive(Clone)]
pub struct OAuthProviderConfig {
    pub authorize_url: String,
    pub token_url: String,
    pub device_auth_url: Option<String>,
    /// Optional OpenAI-style device token polling URL (`/api/accounts/deviceauth/token`).
    pub device_token_url: Option<String>,
    /// Optional separate client_id for device-code auth (used when browser flow uses `dynamic_agent_client`).
    pub device_client_id: Option<String>,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scopes: String,
    /// Optional OAuth `resource` indicator (e.g. `https://api.openai.com/v1` for Codex managed token sharing).
    pub resource: Option<String>,
    pub default_method: ProviderAuthMethod,
    pub supports_device_code: bool,
    pub default_redirect_uri: Option<String>,
    /// When `true`, token exchange and refresh requests are sent as JSON (used by Anthropic).
    pub json_token_requests: bool,
    /// When `true`, initiate subscription sign-in via the local provider CLI (`claude auth login` / `agy acp --login`),
    /// matching T3 Code Nightly (`ClaudeAuth.ts` / `AntigravityDriver.ts`).
    pub use_cli_login: bool,
    /// Optional explicit binary path override for CLI login (primarily for tests).
    pub cli_login_bin: Option<PathBuf>,
}

impl fmt::Debug for OAuthProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthProviderConfig")
            .field("authorize_url", &self.authorize_url)
            .field("token_url", &self.token_url)
            .field("device_auth_url", &self.device_auth_url)
            .field("device_token_url", &self.device_token_url)
            .field("device_client_id", &self.device_client_id)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("scopes", &self.scopes)
            .field("resource", &self.resource)
            .field("default_method", &self.default_method)
            .field("supports_device_code", &self.supports_device_code)
            .field("default_redirect_uri", &self.default_redirect_uri)
            .field("json_token_requests", &self.json_token_requests)
            .field("use_cli_login", &self.use_cli_login)
            .field("cli_login_bin", &self.cli_login_bin)
            .finish()
    }
}

/// Per-provider OAuth configuration map attached to `AppState` / `ServerOptions`.
#[derive(Debug, Clone)]
pub struct OAuthConfigMap {
    configs: BTreeMap<AgentCli, OAuthProviderConfig>,
}

impl Default for OAuthConfigMap {
    fn default() -> Self {
        Self::from_env()
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

impl OAuthConfigMap {
    /// Load OAuth provider defaults with optional environment variable overrides.
    pub fn from_env() -> Self {
        let mut configs = BTreeMap::new();

        // Codex (OpenAI ChatGPT OAuth — T3 Code Nightly `dynamic_agent_client` + device auth)
        let codex_issuer =
            env_non_empty("FACTORY_OAUTH_CODEX_ISSUER").map(|u| u.trim_end_matches('/').to_owned());
        let codex_custom_client_id = env_non_empty("FACTORY_OAUTH_CODEX_CLIENT_ID");
        let codex_is_dynamic = codex_custom_client_id
            .as_deref()
            .is_none_or(|id| id == DEFAULT_CODEX_DYNAMIC_CLIENT_ID)
            && codex_issuer.is_none();
        let codex_device_url = env_non_empty("FACTORY_OAUTH_CODEX_DEVICE_AUTH_URL")
            .or_else(|| {
                codex_issuer
                    .as_ref()
                    .map(|i| format!("{i}/api/accounts/deviceauth/usercode"))
            })
            .or_else(|| Some(DEFAULT_CODEX_DEVICE_AUTH_URL.to_owned()));
        let codex_device_token_url = env_non_empty("FACTORY_OAUTH_CODEX_DEVICE_TOKEN_URL")
            .or_else(|| {
                codex_issuer
                    .as_ref()
                    .map(|i| format!("{i}/api/accounts/deviceauth/token"))
            })
            .or_else(|| Some(DEFAULT_CODEX_DEVICE_TOKEN_URL.to_owned()));
        configs.insert(
            AgentCli::Codex,
            OAuthProviderConfig {
                authorize_url: env_non_empty("FACTORY_OAUTH_CODEX_AUTHORIZE_URL")
                    .or_else(|| {
                        codex_issuer
                            .as_ref()
                            .map(|i| format!("{i}/oauth/authorize"))
                    })
                    .unwrap_or_else(|| DEFAULT_CODEX_AUTHORIZE_URL.to_owned()),
                token_url: env_non_empty("FACTORY_OAUTH_CODEX_TOKEN_URL")
                    .or_else(|| codex_issuer.as_ref().map(|i| format!("{i}/oauth/token")))
                    .unwrap_or_else(|| DEFAULT_CODEX_TOKEN_URL.to_owned()),
                device_auth_url: codex_device_url,
                device_token_url: codex_device_token_url,
                device_client_id: Some(
                    env_non_empty("FACTORY_OAUTH_CODEX_DEVICE_CLIENT_ID")
                        .unwrap_or_else(|| DEFAULT_CODEX_DEVICE_CLIENT_ID.to_owned()),
                ),
                client_id: codex_custom_client_id.unwrap_or_else(|| {
                    if codex_is_dynamic {
                        DEFAULT_CODEX_DYNAMIC_CLIENT_ID.to_owned()
                    } else {
                        DEFAULT_CODEX_DEVICE_CLIENT_ID.to_owned()
                    }
                }),
                client_secret: env_non_empty("FACTORY_OAUTH_CODEX_CLIENT_SECRET"),
                scopes: env_non_empty("FACTORY_OAUTH_CODEX_SCOPES").unwrap_or_else(|| {
                    if codex_is_dynamic {
                        DEFAULT_CODEX_DYNAMIC_SCOPES.to_owned()
                    } else {
                        DEFAULT_CODEX_SCOPES.to_owned()
                    }
                }),
                resource: env_non_empty("FACTORY_OAUTH_CODEX_RESOURCE")
                    .or_else(|| codex_is_dynamic.then(|| DEFAULT_CODEX_RESOURCE.to_owned())),
                default_method: if codex_is_dynamic {
                    ProviderAuthMethod::OAuthCodePaste
                } else {
                    ProviderAuthMethod::OAuthPkce
                },
                supports_device_code: true,
                default_redirect_uri: env_non_empty("FACTORY_OAUTH_CODEX_REDIRECT_URI"),
                json_token_requests: false,
                use_cli_login: false,
                cli_login_bin: None,
            },
        );

        // Claude (Anthropic OAuth — T3 Code Nightly `claude auth login` CLI flow by default)
        let claude_issuer = env_non_empty("FACTORY_OAUTH_CLAUDE_ISSUER")
            .map(|u| u.trim_end_matches('/').to_owned());
        let claude_custom_authorize = env_non_empty("FACTORY_OAUTH_CLAUDE_AUTHORIZE_URL");
        let claude_device_url = env_non_empty("FACTORY_OAUTH_CLAUDE_DEVICE_AUTH_URL");
        let claude_use_cli = claude_issuer.is_none() && claude_custom_authorize.is_none();
        configs.insert(
            AgentCli::Claude,
            OAuthProviderConfig {
                authorize_url: claude_custom_authorize
                    .or_else(|| {
                        claude_issuer
                            .as_ref()
                            .map(|i| format!("{i}/oauth/authorize"))
                    })
                    .unwrap_or_else(|| DEFAULT_CLAUDE_AUTHORIZE_URL.to_owned()),
                token_url: env_non_empty("FACTORY_OAUTH_CLAUDE_TOKEN_URL")
                    .or_else(|| {
                        claude_issuer
                            .as_ref()
                            .map(|i| format!("{i}/v1/oauth/token"))
                    })
                    .unwrap_or_else(|| DEFAULT_CLAUDE_TOKEN_URL.to_owned()),
                supports_device_code: claude_device_url.is_some(),
                device_auth_url: claude_device_url,
                device_token_url: None,
                device_client_id: None,
                client_id: env_non_empty("FACTORY_OAUTH_CLAUDE_CLIENT_ID")
                    .unwrap_or_else(|| DEFAULT_CLAUDE_CLIENT_ID.to_owned()),
                client_secret: env_non_empty("FACTORY_OAUTH_CLAUDE_CLIENT_SECRET"),
                scopes: env_non_empty("FACTORY_OAUTH_CLAUDE_SCOPES")
                    .unwrap_or_else(|| DEFAULT_CLAUDE_SCOPES.to_owned()),
                resource: None,
                default_method: ProviderAuthMethod::OAuthCodePaste,
                default_redirect_uri: env_non_empty("FACTORY_OAUTH_CLAUDE_REDIRECT_URI")
                    .or_else(|| Some(DEFAULT_CLAUDE_REDIRECT_URI.to_owned())),
                json_token_requests: true,
                use_cli_login: claude_use_cli,
                cli_login_bin: env_non_empty("FACTORY_OAUTH_CLAUDE_BIN").map(PathBuf::from),
            },
        );

        // Antigravity (Google OAuth — T3 Code Nightly `agy acp --login` CLI flow when client_id unset)
        let agy_issuer = env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_ISSUER")
            .map(|u| u.trim_end_matches('/').to_owned());
        let agy_device_url = env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_DEVICE_AUTH_URL");
        let agy_client_id =
            env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_CLIENT_ID").unwrap_or_default();
        let agy_use_cli = agy_client_id.is_empty() && agy_issuer.is_none();
        configs.insert(
            AgentCli::Antigravity,
            OAuthProviderConfig {
                authorize_url: env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_AUTHORIZE_URL")
                    .or_else(|| agy_issuer.as_ref().map(|i| format!("{i}/o/oauth2/v2/auth")))
                    .unwrap_or_else(|| DEFAULT_ANTIGRAVITY_AUTHORIZE_URL.to_owned()),
                token_url: env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_TOKEN_URL")
                    .or_else(|| agy_issuer.as_ref().map(|i| format!("{i}/token")))
                    .unwrap_or_else(|| DEFAULT_ANTIGRAVITY_TOKEN_URL.to_owned()),
                supports_device_code: agy_device_url.is_some(),
                device_auth_url: agy_device_url,
                device_token_url: None,
                device_client_id: None,
                client_id: agy_client_id,
                client_secret: env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_CLIENT_SECRET"),
                scopes: env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_SCOPES")
                    .unwrap_or_else(|| DEFAULT_ANTIGRAVITY_SCOPES.to_owned()),
                resource: None,
                default_method: if agy_use_cli {
                    ProviderAuthMethod::OAuthCodePaste
                } else {
                    ProviderAuthMethod::OAuthPkce
                },
                default_redirect_uri: env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_REDIRECT_URI"),
                json_token_requests: false,
                use_cli_login: agy_use_cli,
                cli_login_bin: env_non_empty("FACTORY_OAUTH_ANTIGRAVITY_BIN").map(PathBuf::from),
            },
        );

        Self { configs }
    }

    pub fn get(&self, provider: AgentCli) -> Option<&OAuthProviderConfig> {
        self.configs.get(&provider)
    }

    pub fn insert(&mut self, provider: AgentCli, config: OAuthProviderConfig) {
        self.configs.insert(provider, config);
    }
}

// ---------------------------------------------------------------- in-memory auth flow store

struct CliLoginSession {
    provider: AgentCli,
    child: tokio::process::Child,
    stdin: Option<tokio::process::ChildStdin>,
    stderr_tail: Arc<Mutex<String>>,
    stderr_notify: Arc<Notify>,
    temp_dir: TempDir,
    captured_client_id: Option<String>,
}

impl Drop for CliLoginSession {
    fn drop(&mut self) {
        if self.provider == AgentCli::Claude {
            cleanup_claude_keychain(self.temp_dir.path());
        }
    }
}

type SharedCliLogin = Arc<tokio::sync::Mutex<Option<CliLoginSession>>>;

#[derive(Clone)]
struct PendingAuthFlow {
    flow_id: String,
    created_seq: u64,
    state: Option<String>,
    code_verifier: Option<String>,
    redirect_uri: Option<String>,
    device_code: Option<String>,
    device_user_code: Option<String>,
    dynamic_agent_client: bool,
    resource: Option<String>,
    cli_session: Option<SharedCliLogin>,
    worker_delegated: bool,
    assigned_worker_id: Option<String>,
    submitted_code: Option<String>,
    captured_client_id: Option<String>,
    worker_result_in_flight: bool,
    url_ready: Option<Arc<Notify>>,
    result_ready: Option<Arc<Notify>>,
    loopback_shutdown: Option<Arc<watch::Sender<bool>>>,
    last_poll_at: Option<Instant>,
    exchanging: bool,
    label: Option<String>,
    priority: Option<i32>,
    reconnect_instance_id: Option<String>,
    terminal_at: Option<i64>,
    snapshot: ProviderAuthFlowSnapshot,
}

impl PendingAuthFlow {
    fn is_terminal(&self) -> bool {
        matches!(
            self.snapshot.status,
            ProviderAuthFlowStatus::Completed
                | ProviderAuthFlowStatus::Failed
                | ProviderAuthFlowStatus::Expired
        )
    }

    fn cleanup_and_notify_terminal(&mut self) {
        self.exchanging = false;
        self.worker_result_in_flight = false;
        self.cli_session = None;
        self.submitted_code = None;
        if let Some(tx) = self.loopback_shutdown.take() {
            let _ = tx.send(true);
        }
        if let Some(notify) = &self.url_ready {
            notify.notify_waiters();
        }
        if let Some(notify) = &self.result_ready {
            notify.notify_waiters();
        }
    }
}

#[derive(Default)]
pub(crate) struct AuthFlowStore {
    flows: Mutex<BTreeMap<String, PendingAuthFlow>>,
    next_seq: AtomicU64,
}

impl AuthFlowStore {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, PendingAuthFlow>> {
        match self.flows.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn prune_locked(flows: &mut BTreeMap<String, PendingAuthFlow>, now: i64) {
        for flow in flows.values_mut() {
            if !flow.is_terminal() && flow.snapshot.expires_at <= now {
                flow.snapshot.status = ProviderAuthFlowStatus::Expired;
                flow.snapshot.error = Some("OAuth authorization session expired".to_owned());
                flow.cleanup_and_notify_terminal();
                flow.terminal_at.get_or_insert(now);
            }
        }
        flows.retain(|_, flow| match flow.terminal_at {
            Some(done_at) => now.saturating_sub(done_at) < TERMINAL_RETENTION_SEC,
            None => flow.snapshot.expires_at > now,
        });
    }

    fn insert(&self, mut flow: PendingAuthFlow, now: i64) -> Result<(), ApiError> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        if flows.len() >= MAX_CONCURRENT_FLOWS {
            // Reclaim oldest terminal flow first before rejecting new auth attempts.
            let oldest_terminal = flows
                .iter()
                .filter(|(_, f)| f.is_terminal())
                .min_by_key(|(_, f)| f.terminal_at.unwrap_or(0))
                .map(|(k, _)| k.clone());
            if let Some(evict_id) = oldest_terminal {
                flows.remove(&evict_id);
            }
        }
        if flows.len() >= MAX_CONCURRENT_FLOWS {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too many concurrent OAuth flows in progress",
            ));
        }
        flow.created_seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        flows.insert(flow.flow_id.clone(), flow);
        Ok(())
    }

    fn get_snapshot(&self, flow_id: &str, now: i64) -> Option<ProviderAuthFlowSnapshot> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        flows.get(flow_id).map(|f| f.snapshot.clone())
    }

    fn try_begin_worker_code_submission(
        &self,
        flow_id: &str,
        raw_input: &str,
        now: i64,
    ) -> Result<Option<Arc<Notify>>, ApiError> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        let Some(flow) = flows.get_mut(flow_id) else {
            return Err(ApiError::not_found("OAuth flow not found"));
        };
        if !flow.worker_delegated {
            return Ok(None);
        }
        match flow.snapshot.status {
            ProviderAuthFlowStatus::Expired => {
                return Err(ApiError::bad_request("OAuth flow has expired"));
            }
            ProviderAuthFlowStatus::Completed => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "OAuth flow has already completed",
                ));
            }
            ProviderAuthFlowStatus::Failed => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "OAuth flow has already failed; start a new sign-in",
                ));
            }
            ProviderAuthFlowStatus::PendingDeviceCode => {
                return Err(ApiError::bad_request(
                    "device-code OAuth flows cannot be completed with a pasted code",
                ));
            }
            ProviderAuthFlowStatus::PendingBrowser | ProviderAuthFlowStatus::PendingCodePaste => {}
        }
        if flow.exchanging {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "OAuth flow completion is already in progress",
            ));
        }
        let trimmed = raw_input.trim();
        if trimmed.is_empty() || trimmed.len() > 8_192 || trimmed.chars().any(char::is_control) {
            return Err(ApiError::bad_request(
                "invalid authorization code or callback URL",
            ));
        }
        flow.exchanging = true;
        flow.submitted_code = Some(trimmed.to_owned());
        Ok(Some(
            flow.result_ready
                .clone()
                .unwrap_or_else(|| Arc::new(Notify::new())),
        ))
    }

    fn claim_worker_auth_job(
        &self,
        worker_id: &str,
        available_clis: &[AgentCli],
        now: i64,
    ) -> Option<WorkerAuthJobClaimResponse> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        let candidate_id = flows
            .iter()
            .filter(|(_, f)| {
                f.worker_delegated
                    && !f.is_terminal()
                    && f.assigned_worker_id.is_none()
                    && available_clis.contains(&f.snapshot.provider)
            })
            .min_by_key(|(_, f)| f.created_seq)
            .map(|(id, _)| id.clone())?;
        let flow = flows.get_mut(&candidate_id)?;
        flow.assigned_worker_id = Some(worker_id.to_owned());
        Some(WorkerAuthJobClaimResponse {
            flow_id: flow.flow_id.clone(),
            provider: flow.snapshot.provider,
        })
    }

    fn report_worker_auth_url(
        &self,
        flow_id: &str,
        worker_id: &str,
        raw_auth_url: &str,
        captured_client_id: Option<&str>,
        oauth_configs: &OAuthConfigMap,
        now: i64,
    ) -> Result<(), ApiError> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        let Some(flow) = flows.get_mut(flow_id) else {
            return Err(ApiError::not_found("OAuth flow not found"));
        };
        if !flow.worker_delegated || flow.assigned_worker_id.as_deref() != Some(worker_id) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "worker is not assigned to this OAuth flow",
            ));
        }
        if flow.is_terminal() {
            return Err(ApiError::new(
                StatusCode::GONE,
                "OAuth flow is no longer active",
            ));
        }
        let provider = flow.snapshot.provider;
        let allow_loopback = oauth_configs
            .get(provider)
            .is_some_and(|c| c.cli_login_bin.is_some());
        let Some(validated_url) = validate_cli_sign_in_url(provider, raw_auth_url, allow_loopback)
        else {
            return Err(ApiError::bad_request(
                "invalid CLI OAuth authorization URL for provider",
            ));
        };
        let cleaned_cid = captured_client_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .map(str::to_owned)
            .or_else(|| extract_callback_client_id(&validated_url));
        flow.snapshot.auth_url = Some(validated_url);
        flow.captured_client_id = cleaned_cid;
        flow.snapshot.status = ProviderAuthFlowStatus::PendingCodePaste;
        flow.snapshot.instructions = Some(cli_login_paste_instructions(provider).to_owned());
        if let Some(notify) = &flow.url_ready {
            notify.notify_waiters();
        }
        Ok(())
    }

    fn take_worker_auth_code(
        &self,
        flow_id: &str,
        worker_id: &str,
        now: i64,
    ) -> Result<Option<String>, ApiError> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        let Some(flow) = flows.get_mut(flow_id) else {
            return Err(ApiError::new(
                StatusCode::GONE,
                "OAuth flow expired or not found",
            ));
        };
        if !flow.worker_delegated || flow.assigned_worker_id.as_deref() != Some(worker_id) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "worker is not assigned to this OAuth flow",
            ));
        }
        if flow.is_terminal() {
            return Err(ApiError::new(
                StatusCode::GONE,
                "OAuth flow is no longer active",
            ));
        }
        Ok(flow.submitted_code.take())
    }

    fn begin_worker_auth_result(
        &self,
        flow_id: &str,
        worker_id: &str,
        now: i64,
    ) -> Result<PendingAuthFlow, ApiError> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        let Some(flow) = flows.get_mut(flow_id) else {
            return Err(ApiError::not_found("OAuth flow not found"));
        };
        if !flow.worker_delegated || flow.assigned_worker_id.as_deref() != Some(worker_id) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "worker is not assigned to this OAuth flow",
            ));
        }
        if flow.snapshot.status == ProviderAuthFlowStatus::Expired {
            return Err(ApiError::new(StatusCode::GONE, "OAuth flow has expired"));
        }
        if flow.is_terminal() || flow.worker_result_in_flight {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "OAuth flow result has already been submitted",
            ));
        }
        flow.worker_result_in_flight = true;
        Ok(flow.clone())
    }

    fn cancel_worker_auth_result(&self, flow_id: &str) {
        let mut flows = self.lock();
        if let Some(flow) = flows.get_mut(flow_id)
            && !flow.is_terminal()
        {
            flow.worker_result_in_flight = false;
        }
    }

    fn begin_code_exchange_by_flow_id(
        &self,
        flow_id: &str,
        pasted_state: Option<&str>,
        now: i64,
    ) -> Result<PendingAuthFlow, ApiError> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        let Some(flow) = flows.get_mut(flow_id) else {
            return Err(ApiError::not_found("OAuth flow not found"));
        };
        if flow.snapshot.method == ProviderAuthMethod::OAuthDeviceCode {
            return Err(ApiError::bad_request(
                "device-code OAuth flows cannot be completed with a pasted code",
            ));
        }
        match flow.snapshot.status {
            ProviderAuthFlowStatus::Expired => {
                return Err(ApiError::bad_request("OAuth flow has expired"));
            }
            ProviderAuthFlowStatus::Completed => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "OAuth flow has already completed",
                ));
            }
            ProviderAuthFlowStatus::Failed => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "OAuth flow has already failed; start a new sign-in",
                ));
            }
            ProviderAuthFlowStatus::PendingBrowser | ProviderAuthFlowStatus::PendingCodePaste => {}
            ProviderAuthFlowStatus::PendingDeviceCode => {
                return Err(ApiError::bad_request(
                    "device-code OAuth flows cannot be completed with a pasted code",
                ));
            }
        }
        if flow.exchanging {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "OAuth flow completion is already in progress",
            ));
        }
        if let (Some(expected), Some(candidate)) = (flow.state.as_deref(), pasted_state)
            && !constant_time_eq(expected.as_bytes(), candidate.as_bytes())
        {
            return Err(ApiError::bad_request("OAuth state parameter mismatch"));
        }
        flow.exchanging = true;
        Ok(flow.clone())
    }

    fn cancel_code_exchange(&self, flow_id: &str) {
        let mut flows = self.lock();
        if let Some(flow) = flows.get_mut(flow_id)
            && !flow.is_terminal()
        {
            flow.exchanging = false;
        }
    }

    fn begin_callback_by_state(
        &self,
        candidate_state: &str,
        expected_flow_id: Option<&str>,
        now: i64,
    ) -> Result<PendingAuthFlow, CallbackLookupError> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now);
        // Constant-time scan across all stored states to avoid leaking existence via timing.
        let mut matched_id: Option<String> = None;
        for (id, flow) in flows.iter() {
            if expected_flow_id.is_some_and(|expected| expected != id) {
                continue;
            }
            if let Some(stored) = flow.state.as_deref()
                && constant_time_eq(stored.as_bytes(), candidate_state.as_bytes())
                && matched_id.is_none()
            {
                matched_id = Some(id.clone());
            }
        }
        let Some(flow_id) = matched_id else {
            return Err(CallbackLookupError::NotFound);
        };
        let Some(flow) = flows.get_mut(&flow_id) else {
            return Err(CallbackLookupError::NotFound);
        };
        if flow.snapshot.status == ProviderAuthFlowStatus::Expired {
            return Err(CallbackLookupError::Expired);
        }
        if flow.is_terminal() || flow.exchanging {
            return Err(CallbackLookupError::AlreadyProcessed);
        }
        flow.exchanging = true;
        Ok(flow.clone())
    }

    fn try_begin_device_poll(
        &self,
        flow_id: &str,
        now_epoch_sec: i64,
        now_instant: Instant,
    ) -> Result<DevicePollAction, ApiError> {
        let mut flows = self.lock();
        Self::prune_locked(&mut flows, now_epoch_sec);
        let Some(flow) = flows.get_mut(flow_id) else {
            return Err(ApiError::not_found("OAuth flow not found"));
        };
        if flow.snapshot.status != ProviderAuthFlowStatus::PendingDeviceCode {
            return Ok(DevicePollAction::ReturnSnapshot(Box::new(
                flow.snapshot.clone(),
            )));
        }
        if flow.exchanging {
            return Ok(DevicePollAction::ReturnSnapshot(Box::new(
                flow.snapshot.clone(),
            )));
        }
        let interval = flow
            .snapshot
            .poll_interval_sec
            .unwrap_or(DEFAULT_DEVICE_POLL_INTERVAL_SEC);
        if let Some(last) = flow.last_poll_at
            && now_instant.saturating_duration_since(last) < Duration::from_secs(interval)
        {
            return Ok(DevicePollAction::ReturnSnapshot(Box::new(
                flow.snapshot.clone(),
            )));
        }
        flow.exchanging = true;
        flow.last_poll_at = Some(now_instant);
        Ok(DevicePollAction::PollUpstream(Box::new(flow.clone())))
    }

    fn finish_device_pending(
        &self,
        flow_id: &str,
        slow_down: bool,
    ) -> Option<ProviderAuthFlowSnapshot> {
        let mut flows = self.lock();
        let flow = flows.get_mut(flow_id)?;
        flow.exchanging = false;
        if slow_down {
            let next = flow
                .snapshot
                .poll_interval_sec
                .unwrap_or(DEFAULT_DEVICE_POLL_INTERVAL_SEC)
                .saturating_add(5)
                .min(MAX_DEVICE_POLL_INTERVAL_SEC);
            flow.snapshot.poll_interval_sec = Some(next);
        }
        Some(flow.snapshot.clone())
    }

    fn mark_completed(
        &self,
        flow_id: &str,
        instance: ProviderInstanceSummary,
        now: i64,
    ) -> Option<ProviderAuthFlowSnapshot> {
        let mut flows = self.lock();
        let flow = flows.get_mut(flow_id)?;
        flow.terminal_at = Some(now);
        flow.snapshot.status = ProviderAuthFlowStatus::Completed;
        flow.snapshot.instance = Some(instance);
        flow.snapshot.error = None;
        flow.cleanup_and_notify_terminal();
        Some(flow.snapshot.clone())
    }

    fn mark_failed(
        &self,
        flow_id: &str,
        error: String,
        expired: bool,
        now: i64,
    ) -> Option<ProviderAuthFlowSnapshot> {
        let mut flows = self.lock();
        let flow = flows.get_mut(flow_id)?;
        flow.terminal_at = Some(now);
        flow.snapshot.status = if expired {
            ProviderAuthFlowStatus::Expired
        } else {
            ProviderAuthFlowStatus::Failed
        };
        flow.snapshot.error = Some(error);
        flow.cleanup_and_notify_terminal();
        Some(flow.snapshot.clone())
    }
}

enum CallbackLookupError {
    NotFound,
    Expired,
    AlreadyProcessed,
}

enum DevicePollAction {
    ReturnSnapshot(Box<ProviderAuthFlowSnapshot>),
    PollUpstream(Box<PendingAuthFlow>),
}

// ---------------------------------------------------------------- per-instance refresh lock map

#[derive(Default)]
pub(crate) struct RefreshLockMap {
    locks: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl RefreshLockMap {
    pub(crate) fn lock_for(&self, instance_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = match self.locks.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        map.entry(instance_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub(crate) fn remove(&self, instance_id: &str) {
        let mut map = match self.locks.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        map.remove(instance_id);
    }
}

// ---------------------------------------------------------------- pure helpers

fn provider_display_name(provider: AgentCli) -> &'static str {
    match provider {
        AgentCli::Codex => "Codex",
        AgentCli::Claude => "Claude",
        AgentCli::Antigravity => "Antigravity",
    }
}

fn valid_flow_id(id: &str) -> bool {
    id.starts_with("flow_")
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Generate a URL-safe random token with >256 bits of OS entropy (48 bytes -> 64 base64url chars).
fn random_url_token() -> String {
    let mut bytes = [0u8; 48];
    bytes[0..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..32].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[32..48].copy_from_slice(Uuid::new_v4().as_bytes());
    base64url_encode(&bytes)
}

fn percent_encode_form(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

fn encode_form_body(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        out.push_str(&percent_encode_form(k));
        out.push('=');
        out.push_str(&percent_encode_form(v));
    }
    out
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn sanitize_oauth_error(raw: &str, secrets: &[&str]) -> String {
    let mut scrubbed = raw.to_owned();
    for secret in secrets {
        if !secret.is_empty() && secret.len() >= 6 {
            scrubbed = scrubbed.replace(secret, "[REDACTED]");
        }
    }
    let clean: String = scrubbed
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return "OAuth provider request failed".to_owned();
    }
    trimmed.chars().take(MAX_OAUTH_ERROR_CHARS).collect()
}

fn validate_callback_base_url(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "callback_base_url must be a valid http or https URL",
        ));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| ApiError::bad_request("callback_base_url is not a valid URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::bad_request(
            "callback_base_url scheme must be http or https",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(ApiError::bad_request(
            "callback_base_url must include a host",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ApiError::bad_request(
            "callback_base_url must not contain credentials",
        ));
    }
    if let Some(after_scheme) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let authority = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.contains('@') {
            return Err(ApiError::bad_request(
                "callback_base_url must not contain credentials",
            ));
        }
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ApiError::bad_request(
            "callback_base_url must not contain a query string or fragment",
        ));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

fn resolve_callback_url(
    explicit_base: Option<&str>,
    headers: &HeaderMap,
) -> Result<String, ApiError> {
    let base = if let Some(raw) = explicit_base.map(str::trim).filter(|s| !s.is_empty()) {
        validate_callback_base_url(raw)?
    } else if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
    {
        validate_callback_base_url(origin)?
    } else {
        let proto = match headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) if p.eq_ignore_ascii_case("https") => "https",
            Some(p) if p.eq_ignore_ascii_case("http") => "http",
            Some(_) => {
                return Err(ApiError::bad_request(
                    "X-Forwarded-Proto must be http or https",
                ));
            }
            None => "http",
        };
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|h| {
                !h.is_empty()
                    && !h.chars().any(|c| {
                        c.is_control()
                            || c.is_whitespace()
                            || matches!(c, '/' | '?' | '#' | '@' | '\\')
                    })
            })
            .ok_or_else(|| {
                ApiError::bad_request(
                    "unable to determine Coordinator callback URL; provide callback_base_url or Host header",
                )
            })?;
        validate_callback_base_url(&format!("{proto}://{host}"))?
    };

    if base.ends_with(CALLBACK_PATH) {
        Ok(base)
    } else {
        Ok(format!("{base}{CALLBACK_PATH}"))
    }
}

fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(h) = host else {
        return false;
    };
    let lower = h.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

fn is_loopback_request(explicit_base: Option<&str>, headers: &HeaderMap) -> bool {
    if let Some(raw) = explicit_base.map(str::trim).filter(|s| !s.is_empty()) {
        return reqwest::Url::parse(raw)
            .ok()
            .is_some_and(|u| is_loopback_host(u.host_str()));
    }
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
    {
        return reqwest::Url::parse(origin)
            .ok()
            .is_some_and(|u| is_loopback_host(u.host_str()));
    }
    if let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return reqwest::Url::parse(&format!("http://{host}"))
            .ok()
            .is_some_and(|u| is_loopback_host(u.host_str()));
    }
    false
}

fn cli_login_paste_instructions(provider: AgentCli) -> &'static str {
    match provider {
        AgentCli::Claude => {
            "Sign in with Claude in the opened browser tab, copy the one-time code shown by claude.ai, and paste it below."
        }
        AgentCli::Antigravity => {
            "Sign in with Google in the opened browser tab, then copy the authorization code (or full landing URL) and paste it below."
        }
        AgentCli::Codex => {
            "Sign in in the opened browser tab, then paste the authorization code or callback URL below."
        }
    }
}

fn is_codex_dynamic_agent_client(provider: AgentCli, cfg: &OAuthProviderConfig) -> bool {
    provider == AgentCli::Codex && cfg.client_id == DEFAULT_CODEX_DYNAMIC_CLIENT_ID
}

fn is_openai_deviceauth_endpoint(url: &str) -> bool {
    url.trim_end_matches('/').ends_with("/deviceauth/usercode")
}

fn ephemeral_loopback_callback_uri() -> String {
    let bytes = Uuid::new_v4().into_bytes();
    let raw = u16::from_be_bytes([bytes[0], bytes[1]]);
    let port = 49_152 + (raw % 16_383);
    format!("http://127.0.0.1:{port}/auth/callback")
}

fn extract_callback_client_id(code_or_url: &str) -> Option<String> {
    let trimmed = code_or_url.trim();
    let parsed = if trimmed.contains("://") {
        reqwest::Url::parse(trimmed).ok()?
    } else if trimmed.contains("client_id=") {
        let synthetic = format!(
            "https://callback.invalid/?{}",
            trimmed.trim_start_matches('?')
        );
        reqwest::Url::parse(&synthetic).ok()?
    } else {
        return None;
    };
    parsed
        .query_pairs()
        .find(|(k, _)| k == "client_id")
        .map(|(_, v)| v.trim().to_owned())
        .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
}

fn build_authorize_url(
    provider: AgentCli,
    cfg: &OAuthProviderConfig,
    method: ProviderAuthMethod,
    redirect_uri: &str,
    state: &str,
    code_verifier: &str,
    nonce: Option<&str>,
) -> Result<String, ApiError> {
    let mut url = reqwest::Url::parse(&cfg.authorize_url).map_err(|_| ApiError::internal())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ApiError::bad_request(
            "configured OAuth authorize_url must use http or https",
        ));
    }
    let challenge = pkce_code_challenge_s256(code_verifier);
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("response_type", "code");
        qp.append_pair("client_id", &cfg.client_id);
        qp.append_pair("redirect_uri", redirect_uri);
        if !cfg.scopes.trim().is_empty() {
            qp.append_pair("scope", &cfg.scopes);
        }
        qp.append_pair("state", state);
        qp.append_pair("code_challenge", &challenge);
        qp.append_pair("code_challenge_method", "S256");
        match provider {
            AgentCli::Codex if is_codex_dynamic_agent_client(provider, cfg) => {
                // Exact T3 Code Nightly CodexChatGptAuth.ts dynamic_agent_client parameters.
                let host_id = format!("urn:uuid:{}", Uuid::new_v4());
                qp.append_pair("agent_name_hint", "Factory");
                qp.append_pair("ext_agent_host_id", &host_id);
                if let Some(resource) = cfg.resource.as_deref() {
                    qp.append_pair("resource", resource);
                }
                if let Some(n) = nonce {
                    qp.append_pair("nonce", n);
                }
            }
            AgentCli::Codex => {
                if let Some(resource) = cfg.resource.as_deref() {
                    qp.append_pair("resource", resource);
                }
                qp.append_pair("id_token_add_organizations", "true");
                qp.append_pair("codex_cli_simplified_flow", "true");
            }
            AgentCli::Claude => {
                if method == ProviderAuthMethod::OAuthCodePaste {
                    qp.append_pair("code", "true");
                }
            }
            AgentCli::Antigravity => {
                qp.append_pair("access_type", "offline");
                qp.append_pair("prompt", "consent");
            }
        }
    }
    Ok(url.into())
}

fn validate_cli_sign_in_url(provider: AgentCli, raw: &str, allow_loopback: bool) -> Option<String> {
    let token = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | ',' | ';'));
    if token.is_empty() || token.len() > 16_384 || token.chars().any(char::is_whitespace) {
        return None;
    }
    let parsed = reqwest::Url::parse(token).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if parsed.scheme() == "http" {
        if allow_loopback && matches!(host.as_str(), "127.0.0.1" | "localhost") {
            return Some(token.to_owned());
        }
        return None;
    }
    if parsed.scheme() != "https" {
        return None;
    }
    let allowed = match provider {
        AgentCli::Claude => {
            host == "claude.ai"
                || host.ends_with(".claude.ai")
                || host == "claude.com"
                || host.ends_with(".claude.com")
                || host == "anthropic.com"
                || host.ends_with(".anthropic.com")
        }
        AgentCli::Antigravity => {
            host == "accounts.google.com" || host.ends_with(".accounts.google.com")
        }
        AgentCli::Codex => host == "auth.openai.com",
    };
    allowed.then(|| token.to_owned())
}

fn extract_sign_in_url_from_line(
    provider: AgentCli,
    line: &str,
    allow_loopback: bool,
) -> Option<String> {
    for part in line.split_whitespace() {
        if (part.starts_with("https://") || (allow_loopback && part.starts_with("http://")))
            && let Some(valid) = validate_cli_sign_in_url(provider, part, allow_loopback)
        {
            return Some(valid);
        }
    }
    None
}

#[cfg(unix)]
fn set_dir_mode_0700(path: &StdPath) -> Result<(), ApiError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
        tracing::error!(error = %e, "failed to chmod CLI login tempdir");
        ApiError::internal()
    })
}

#[cfg(not(unix))]
fn set_dir_mode_0700(_path: &StdPath) -> Result<(), ApiError> {
    Ok(())
}

fn read_regular_json_file(path: &StdPath) -> Result<Value, ApiError> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "provider CLI finished without writing credentials",
        )
    })?;
    if !meta.file_type().is_file() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "provider CLI credential path is not a regular file",
        ));
    }
    if meta.len() > MAX_CLI_CREDENTIAL_BYTES {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "provider CLI credential file exceeds maximum allowed size",
        ));
    }
    let bytes = std::fs::read(path).map_err(|_| ApiError::internal())?;
    serde_json::from_slice(&bytes).map_err(|_| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "provider CLI credential file is not valid JSON",
        )
    })
}

const MAX_CLI_STDERR_BYTES: usize = 4_096;

#[cfg(target_os = "macos")]
fn claude_keychain_service_names(dir: &StdPath) -> Vec<String> {
    let mut paths = Vec::new();
    let raw = dir.to_string_lossy().into_owned();
    if !raw.is_empty() {
        paths.push(raw);
    }
    if let Ok(canon) = dir.canonicalize() {
        let canon_str = canon.to_string_lossy().into_owned();
        if !canon_str.is_empty() && !paths.iter().any(|p| p == &canon_str) {
            paths.push(canon_str);
        }
    }
    paths
        .into_iter()
        .map(|p| {
            let digest = factory_core::sha256(p.as_bytes());
            let prefix = digest.get(..8).unwrap_or(&digest);
            format!("Claude Code-credentials-{prefix}")
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn read_claude_keychain_json(dir: &StdPath) -> Option<Value> {
    for service in claude_keychain_service_names(dir) {
        let out = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", &service, "-w"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok();
        let Some(out) = out else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if out.stdout.len() as u64 <= MAX_CLI_CREDENTIAL_BYTES
            && let Ok(val) = serde_json::from_slice::<Value>(&out.stdout)
        {
            return Some(val);
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn read_claude_keychain_json(_dir: &StdPath) -> Option<Value> {
    None
}

#[cfg(target_os = "macos")]
fn cleanup_claude_keychain(dir: &StdPath) {
    for service in claude_keychain_service_names(dir) {
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(target_os = "macos"))]
fn cleanup_claude_keychain(_dir: &StdPath) {}

fn parse_expiry_timestamp(val: &Value) -> Option<i64> {
    if let Some(n) = val.as_i64().filter(|&v| v > 0) {
        return Some(if n > 10_000_000_000 { n / 1000 } else { n });
    }
    if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty())
        && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
    {
        let ts = dt.timestamp();
        if ts > 0 {
            return Some(ts);
        }
    }
    None
}

fn read_claude_cli_credentials(dir: &StdPath) -> Result<TokenEndpointResponse, ApiError> {
    let creds = match read_regular_json_file(&dir.join(".credentials.json")) {
        Ok(val) => val,
        Err(file_err) => match read_claude_keychain_json(dir) {
            Some(val) => val,
            #[cfg(target_os = "macos")]
            None if matches!(std::fs::symlink_metadata(dir.join(".credentials.json")), Err(e) if e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Err(ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    factory_core::CLAUDE_KEYCHAIN_ERROR,
                ));
            }
            None => return Err(file_err),
        },
    };
    let oauth = creds.get("claudeAiOauth").ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Claude login did not produce claudeAiOauth credentials",
        )
    })?;
    let access_token = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Claude credentials missing accessToken",
            )
        })?;
    let refresh_token = oauth
        .get("refreshToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned);
    let expires_at = oauth
        .get("expiresAt")
        .and_then(Value::as_i64)
        .filter(|&v| v > 0)
        .map(|v| if v > 10_000_000_000 { v / 1000 } else { v });

    let mut email = None;
    let mut account_id = None;
    let claude_json = dir.join(".claude.json");
    if let Ok(meta_json) = read_regular_json_file(&claude_json)
        && let Some(acct) = meta_json.get("oauthAccount")
    {
        email = clean_identity_field(acct.get("emailAddress").and_then(Value::as_str));
        account_id = clean_identity_field(
            acct.get("organizationUuid")
                .or_else(|| acct.get("accountUuid"))
                .and_then(Value::as_str),
        );
    }

    let mut extra = BTreeMap::new();
    if let Some(sub_type) = oauth.get("subscriptionType").and_then(Value::as_str)
        && !sub_type.trim().is_empty()
    {
        extra.insert("subscription_type".to_owned(), sub_type.trim().to_owned());
    }
    Ok(TokenEndpointResponse {
        access_token,
        refresh_token,
        id_token: None,
        expires_in: None,
        expires_at,
        account_id,
        email,
        extra,
    })
}

fn read_antigravity_cli_credentials(
    dir: &StdPath,
    captured_client_id: Option<&str>,
) -> Result<TokenEndpointResponse, ApiError> {
    let token_path = dir.join("antigravity-oauth-token");
    let val = read_regular_json_file(&token_path)?;
    // `agy acp --login` writes `{ "token": { "access_token", "refresh_token", "token_type", "expiry", "expires_in" }, "auth_method", "id_token_email" }`.
    // Support both the nested `token` schema and legacy flat top-level fields.
    let token_obj = val.get("token").filter(|v| v.is_object()).unwrap_or(&val);
    let access_token = token_obj
        .get("access_token")
        .or_else(|| val.get("access_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Antigravity credentials missing access_token",
            )
        })?;
    let refresh_token = token_obj
        .get("refresh_token")
        .or_else(|| val.get("refresh_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned);
    let id_token = token_obj
        .get("id_token")
        .or_else(|| val.get("id_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned);
    let expires_at = token_obj
        .get("expiry")
        .and_then(parse_expiry_timestamp)
        .or_else(|| {
            token_obj
                .get("expiry_date")
                .and_then(parse_expiry_timestamp)
        })
        .or_else(|| token_obj.get("expires_at").and_then(parse_expiry_timestamp))
        .or_else(|| val.get("expiry").and_then(parse_expiry_timestamp))
        .or_else(|| val.get("expiry_date").and_then(parse_expiry_timestamp))
        .or_else(|| val.get("expires_at").and_then(parse_expiry_timestamp))
        .or_else(|| {
            token_obj
                .get("expires_in")
                .or_else(|| val.get("expires_in"))
                .and_then(Value::as_i64)
                .filter(|&secs| secs > 0)
                .map(|secs| now_epoch().saturating_add(secs))
        });
    let email = clean_identity_field(
        val.get("id_token_email")
            .or_else(|| val.get("email"))
            .or_else(|| token_obj.get("id_token_email"))
            .or_else(|| token_obj.get("email"))
            .and_then(Value::as_str),
    );
    let mut extra = BTreeMap::new();
    if let Some(cid) = captured_client_id.filter(|s| !s.trim().is_empty()) {
        extra.insert("client_id".to_owned(), cid.trim().to_owned());
    }
    if let Some(tt) = token_obj
        .get("token_type")
        .or_else(|| val.get("token_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
    {
        extra.insert("token_type".to_owned(), tt.to_owned());
    }
    if let Some(am) = val
        .get("auth_method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
    {
        extra.insert("auth_method".to_owned(), am.to_owned());
    }
    Ok(TokenEndpointResponse {
        access_token,
        refresh_token,
        id_token,
        expires_in: None,
        expires_at,
        account_id: None,
        email,
        extra,
    })
}

enum CliLoginStartError {
    BinaryNotFound,
    Other(ApiError),
}

async fn start_cli_login(
    provider: AgentCli,
    cfg: &OAuthProviderConfig,
) -> Result<(String, CliLoginSession), CliLoginStartError> {
    let temp_dir = tempfile::Builder::new()
        .prefix("factory-oauth-cli-")
        .tempdir()
        .map_err(|_| CliLoginStartError::Other(ApiError::internal()))?;
    set_dir_mode_0700(temp_dir.path()).map_err(CliLoginStartError::Other)?;

    let allow_loopback = cfg.cli_login_bin.is_some();
    let binary = cfg
        .cli_login_bin
        .clone()
        .unwrap_or_else(|| PathBuf::from(provider.binary()));

    let mut cmd = tokio::process::Command::new(&binary);
    factory_core::configure_provider_login(cmd.as_std_mut(), provider, temp_dir.path());
    cmd.current_dir(temp_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    match provider {
        AgentCli::Claude => {
            cmd.args(["auth", "login", "--claudeai"]);
        }
        AgentCli::Antigravity => {
            cmd.args([
                "acp",
                "--gemini-dir",
                &temp_dir.path().to_string_lossy(),
                "--app-data-dir",
                "antigravity-acp",
                "--login",
            ])
            .env("GEMINI_HOME", temp_dir.path())
            .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
            .env("SSH_CONNECTION", "127.0.0.1 1 127.0.0.1 22");
        }
        AgentCli::Codex => {
            return Err(CliLoginStartError::Other(ApiError::bad_request(
                "CLI login is not used for Codex; use ChatGPT OAuth or device code",
            )));
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliLoginStartError::BinaryNotFound
        } else {
            CliLoginStartError::Other(ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("failed to start {} CLI sign-in: {e}", provider.binary()),
            ))
        }
    })?;

    let stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CliLoginStartError::Other(ApiError::internal()))?;
    let stderr = child.stderr.take();
    let stderr_tail: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let stderr_notify = Arc::new(Notify::new());
    // Drain stderr in background into a small tail buffer so the CLI never blocks and errors can be surfaced.
    if let Some(mut err_pipe) = stderr {
        let stderr_buf = stderr_tail.clone();
        let notify = stderr_notify.clone();
        tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = tokio::io::AsyncReadExt::read(&mut err_pipe, &mut chunk).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&chunk[..n]);
                if let Ok(mut guard) = stderr_buf.lock() {
                    guard.push_str(&text);
                    if guard.len() > MAX_CLI_STDERR_BYTES {
                        let excess = guard.len() - MAX_CLI_STDERR_BYTES;
                        let cut = guard
                            .char_indices()
                            .find(|(idx, _)| *idx >= excess)
                            .map_or(guard.len(), |(idx, _)| idx);
                        guard.drain(..cut);
                    }
                }
                notify.notify_waiters();
            }
        });
    }

    let mut lines = BufReader::new(stdout).lines();
    let found_url = tokio::time::timeout(CLI_LOGIN_URL_TIMEOUT, async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(url) = extract_sign_in_url_from_line(provider, &line, allow_loopback) {
                return Some(url);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();

    let Some(auth_url) = found_url else {
        let _ = child.kill().await;
        return Err(CliLoginStartError::Other(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!(
                "{} CLI stopped before printing an OAuth sign-in URL",
                provider_display_name(provider)
            ),
        )));
    };

    // Keep draining stdout in background so the child never stalls on output after printing the URL.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });

    let captured_client_id = extract_callback_client_id(&auth_url);
    Ok((
        auth_url,
        CliLoginSession {
            provider,
            child,
            stdin,
            stderr_tail,
            stderr_notify,
            temp_dir,
            captured_client_id,
        },
    ))
}

enum CliWaitOutcome {
    Exited(std::process::ExitStatus),
    IncompleteClaudeCode,
    WaitError,
    TimedOut,
}

fn has_incomplete_claude_code_notice(stderr_tail: &Arc<Mutex<String>>) -> bool {
    stderr_tail.lock().is_ok_and(|buf| {
        let lower = buf.to_ascii_lowercase();
        lower.contains("doesn't look like the full code") || lower.contains("including the #")
    })
}

async fn wait_for_cli_completion(
    provider: AgentCli,
    child: &mut tokio::process::Child,
    stderr_tail: &Arc<Mutex<String>>,
    stderr_notify: &Arc<Notify>,
    timeout: Duration,
) -> CliWaitOutcome {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if provider == AgentCli::Claude && has_incomplete_claude_code_notice(stderr_tail) {
            return CliWaitOutcome::IncompleteClaudeCode;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return CliWaitOutcome::TimedOut;
        }
        let notified = stderr_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if provider == AgentCli::Claude && has_incomplete_claude_code_notice(stderr_tail) {
            return CliWaitOutcome::IncompleteClaudeCode;
        }
        tokio::select! {
            res = child.wait() => {
                return match res {
                    Ok(status) => CliWaitOutcome::Exited(status),
                    Err(_) => CliWaitOutcome::WaitError,
                };
            }
            _ = &mut notified, if provider == AgentCli::Claude => {
                if has_incomplete_claude_code_notice(stderr_tail) {
                    return CliWaitOutcome::IncompleteClaudeCode;
                }
            }
            _ = tokio::time::sleep(remaining) => {
                return CliWaitOutcome::TimedOut;
            }
        }
    }
}

fn summarize_cli_stderr(stderr_tail: &Arc<Mutex<String>>, secret_code: &str) -> Option<String> {
    let raw = stderr_tail.lock().ok()?.clone();
    let redacted = if !secret_code.is_empty() {
        raw.replace(secret_code, "[REDACTED]")
    } else {
        raw
    };
    let line = redacted
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("http://") && !l.starts_with("https://"))?;
    let clean: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(180).collect())
    }
}

async fn complete_cli_login(
    session: &mut CliLoginSession,
    raw_input: &str,
) -> Result<TokenEndpointResponse, ApiError> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() || trimmed.len() > 8_192 || trimmed.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "invalid authorization code or callback URL",
        ));
    }
    let Some(mut stdin) = session.stdin.take() else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "sign-in code was already submitted",
        ));
    };
    let line = format!("{trimmed}\n");
    if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
        let _ = session.child.kill().await;
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "sign-in session ended before the code could be delivered; start again",
        ));
    }

    // Keep stdin open until the CLI exits (matches T3 Code Nightly ClaudeAuth.ts).
    let wait_outcome = wait_for_cli_completion(
        session.provider,
        &mut session.child,
        &session.stderr_tail,
        &session.stderr_notify,
        CLI_LOGIN_COMPLETE_TIMEOUT,
    )
    .await;
    drop(stdin);

    let status = match wait_outcome {
        CliWaitOutcome::Exited(status) => status,
        CliWaitOutcome::IncompleteClaudeCode => {
            let _ = session.child.kill().await;
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Paste the full Claude code including the '#' character in the middle, then start sign-in again",
            ));
        }
        CliWaitOutcome::WaitError => {
            let _ = session.child.kill().await;
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "sign-in process failed unexpectedly",
            ));
        }
        CliWaitOutcome::TimedOut => {
            let _ = session.child.kill().await;
            return Err(ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "timed out waiting for provider CLI to finish sign-in",
            ));
        }
    };

    if !status.success() {
        let msg = match summarize_cli_stderr(&session.stderr_tail, trimmed) {
            Some(hint) => format!(
                "{} sign-in failed: {hint}",
                provider_display_name(session.provider)
            ),
            None => format!(
                "{} sign-in rejected the pasted code or URL; start sign-in again",
                provider_display_name(session.provider)
            ),
        };
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg));
    }

    match session.provider {
        AgentCli::Claude => read_claude_cli_credentials(session.temp_dir.path()),
        AgentCli::Antigravity => read_antigravity_cli_credentials(
            &session.temp_dir.path().join("antigravity-acp"),
            session.captured_client_id.as_deref(),
        ),
        AgentCli::Codex => Err(ApiError::internal()),
    }
}

// ---------------------------------------------------------------- OAuth HTTP exchange

#[derive(Debug, Default)]
struct TokenEndpointResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<i64>,
    expires_at: Option<i64>,
    account_id: Option<String>,
    email: Option<String>,
    extra: BTreeMap<String, String>,
}

#[derive(Debug)]
enum OAuthExchangeError {
    Pending { slow_down: bool },
    Expired(String),
    Denied(String),
    Temporary(String),
    InvalidGrant(String),
    Failed(String),
}

impl OAuthExchangeError {
    fn message(&self) -> &str {
        match self {
            Self::Pending { .. } => "authorization pending",
            Self::Expired(m)
            | Self::Denied(m)
            | Self::Temporary(m)
            | Self::InvalidGrant(m)
            | Self::Failed(m) => m,
        }
    }
}

#[derive(Debug, Default)]
struct ExtractedIdentity {
    email: Option<String>,
    account_id: Option<String>,
    display_identity: Option<String>,
    account_fingerprint: String,
}

fn clean_identity_field(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.chars().take(160).collect())
}

fn extract_identity(
    provider: AgentCli,
    resp: &TokenEndpointResponse,
    existing_account_id: Option<&str>,
    existing_email: Option<&str>,
) -> ExtractedIdentity {
    let mut email = clean_identity_field(resp.email.as_deref());
    let mut account_id = clean_identity_field(resp.account_id.as_deref());
    let mut sub: Option<String> = None;

    for token in [resp.id_token.as_deref(), Some(resp.access_token.as_str())]
        .into_iter()
        .flatten()
    {
        let Some(claims) = decode_jwt_claims_unverified(token) else {
            continue;
        };
        if email.is_none() {
            email = clean_identity_field(
                claims
                    .get("email")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        claims
                            .get("https://api.openai.com/profile")
                            .and_then(|v| v.get("email"))
                            .and_then(Value::as_str)
                    })
                    .or_else(|| {
                        claims
                            .get("preferred_username")
                            .and_then(Value::as_str)
                            .filter(|u| u.contains('@'))
                    }),
            );
        }
        if account_id.is_none() {
            account_id = clean_identity_field(
                claims
                    .get("https://api.openai.com/auth")
                    .and_then(|v| v.get("chatgpt_account_id"))
                    .and_then(Value::as_str)
                    .or_else(|| claims.get("account_id").and_then(Value::as_str))
                    .or_else(|| claims.get("org_id").and_then(Value::as_str)),
            );
        }
        if sub.is_none() {
            sub = clean_identity_field(claims.get("sub").and_then(Value::as_str));
        }
    }

    if email.is_none() {
        email = clean_identity_field(existing_email);
    }
    if account_id.is_none() {
        account_id = clean_identity_field(existing_account_id).or_else(|| sub.clone());
    }
    let display_identity = email
        .clone()
        .or_else(|| account_id.clone())
        .or_else(|| sub.clone());
    let fingerprint_seed = account_id
        .as_deref()
        .or(email.as_deref())
        .or(sub.as_deref())
        .map(|ident| format!("{}:{ident}", provider_slug(provider)))
        .unwrap_or_else(|| resp.access_token.clone());
    let account_fingerprint = fingerprint_secret(&fingerprint_seed);

    ExtractedIdentity {
        email,
        account_id,
        display_identity,
        account_fingerprint,
    }
}

async fn read_bounded_body(resp: reqwest::Response) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length()
        && len > MAX_OAUTH_RESPONSE_BYTES as u64
    {
        return Err("OAuth provider response exceeded maximum allowed size".to_owned());
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|_| "failed to read OAuth provider response body".to_owned())?;
    if bytes.len() > MAX_OAUTH_RESPONSE_BYTES {
        return Err("OAuth provider response exceeded maximum allowed size".to_owned());
    }
    Ok(bytes.to_vec())
}

fn parse_oauth_error(status: StatusCode, body: &[u8], secrets: &[&str]) -> OAuthExchangeError {
    if status.is_server_error()
        || matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        )
    {
        return OAuthExchangeError::Temporary(format!(
            "OAuth provider returned HTTP {}",
            status.as_u16()
        ));
    }
    if let Ok(val) = serde_json::from_slice::<Value>(body) {
        let code = val
            .get("error")
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("type").and_then(Value::as_str))
                    .or_else(|| e.get("code").and_then(Value::as_str))
            })
            .unwrap_or_default();
        let desc = val
            .get("error_description")
            .and_then(Value::as_str)
            .or_else(|| {
                val.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
            })
            .or_else(|| val.get("message").and_then(Value::as_str))
            .unwrap_or_default();
        match code {
            "authorization_pending" => {
                return OAuthExchangeError::Pending { slow_down: false };
            }
            "slow_down" => {
                return OAuthExchangeError::Pending { slow_down: true };
            }
            "expired_token" => {
                let msg = if desc.is_empty() {
                    "OAuth device code expired".to_owned()
                } else {
                    sanitize_oauth_error(desc, secrets)
                };
                return OAuthExchangeError::Expired(msg);
            }
            "access_denied" => {
                let msg = if desc.is_empty() {
                    "OAuth authorization was denied".to_owned()
                } else {
                    sanitize_oauth_error(desc, secrets)
                };
                return OAuthExchangeError::Denied(msg);
            }
            _ => {}
        }
        let combined = match (code.is_empty(), desc.is_empty()) {
            (false, false) => format!("{code}: {desc}"),
            (false, true) => code.to_owned(),
            (true, false) => desc.to_owned(),
            (true, true) => format!("OAuth token endpoint returned HTTP {}", status.as_u16()),
        };
        let message = sanitize_oauth_error(&combined, secrets);
        return match code {
            "temporarily_unavailable" | "server_error" => OAuthExchangeError::Temporary(message),
            "invalid_grant"
            | "invalid_refresh_token"
            | "token_expired"
            | "refresh_token_expired"
            | "refresh_token_invalidated"
            | "refresh_token_reused" => OAuthExchangeError::InvalidGrant(message),
            _ => OAuthExchangeError::Failed(message),
        };
    }
    let text = String::from_utf8_lossy(body);
    let raw = if text.trim().is_empty() {
        format!("OAuth token endpoint returned HTTP {}", status.as_u16())
    } else {
        format!("HTTP {}: {}", status.as_u16(), text.trim())
    };
    OAuthExchangeError::Failed(sanitize_oauth_error(&raw, secrets))
}

fn parse_token_response(
    status: StatusCode,
    body: &[u8],
    secrets: &[&str],
) -> Result<TokenEndpointResponse, OAuthExchangeError> {
    if status.is_redirection() {
        return Err(OAuthExchangeError::Failed(
            "OAuth token endpoint returned an unexpected redirect".to_owned(),
        ));
    }
    if !status.is_success() {
        return Err(parse_oauth_error(status, body, secrets));
    }
    let val: Value = serde_json::from_slice(body).map_err(|_| {
        OAuthExchangeError::Failed("OAuth token endpoint returned invalid JSON".to_owned())
    })?;
    let Some(access_token) = val
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
        .map(str::to_owned)
    else {
        return Err(OAuthExchangeError::Failed(
            "OAuth token response missing access_token".to_owned(),
        ));
    };
    let refresh_token = val
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
        .map(str::to_owned);
    let id_token = val
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
        .map(str::to_owned);
    let expires_in = val
        .get("expires_in")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .filter(|&v| v > 0);
    let expires_at = val
        .get("expires_at")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .filter(|&v| v > 0);
    let account_id = val
        .get("account_id")
        .and_then(Value::as_str)
        .or_else(|| {
            val.get("organization")
                .and_then(|o| o.get("uuid"))
                .and_then(Value::as_str)
        })
        .map(str::to_owned);
    let email = val
        .get("email")
        .and_then(Value::as_str)
        .or_else(|| {
            val.get("account")
                .and_then(|a| a.get("email_address"))
                .and_then(Value::as_str)
        })
        .map(str::to_owned);
    let mut extra = BTreeMap::new();
    if let Some(earliest) = val
        .get("earliest_refresh_at")
        .and_then(parse_expiry_timestamp)
    {
        extra.insert("earliest_refresh_at".to_owned(), earliest.to_string());
    }
    if let Some(scope) = val.get("scope").and_then(Value::as_str)
        && !scope.trim().is_empty()
    {
        extra.insert("scope".to_owned(), scope.trim().to_owned());
    }
    if let Some(token_type) = val.get("token_type").and_then(Value::as_str)
        && !token_type.trim().is_empty()
    {
        extra.insert("token_type".to_owned(), token_type.trim().to_owned());
    }
    Ok(TokenEndpointResponse {
        access_token,
        refresh_token,
        id_token,
        expires_in,
        expires_at,
        account_id,
        email,
        extra,
    })
}

async fn post_token_request(
    client: &reqwest::Client,
    cfg: &OAuthProviderConfig,
    pairs: Vec<(&str, &str)>,
    secrets_to_redact: &[&str],
) -> Result<TokenEndpointResponse, OAuthExchangeError> {
    let token_url = validate_upstream_url(&cfg.token_url)
        .map_err(|e| OAuthExchangeError::Failed(sanitize_oauth_error(&e.to_string(), &[])))?;

    let mut req = client
        .post(&token_url)
        .timeout(OAUTH_HTTP_TIMEOUT)
        .header(header::ACCEPT, "application/json");
    if cfg.json_token_requests {
        let mut obj = serde_json::Map::new();
        for (k, v) in &pairs {
            obj.insert((*k).to_owned(), Value::String((*v).to_owned()));
        }
        req = req
            .header(header::CONTENT_TYPE, "application/json")
            .json(&Value::Object(obj));
    } else {
        req = req
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(encode_form_body(&pairs));
    }

    let resp = req.send().await.map_err(|e| {
        OAuthExchangeError::Temporary(sanitize_oauth_error(
            &format!("OAuth token request failed: {e}"),
            secrets_to_redact,
        ))
    })?;
    let status = resp.status();
    let body = read_bounded_body(resp)
        .await
        .map_err(OAuthExchangeError::Temporary)?;
    parse_token_response(status, &body, secrets_to_redact)
}

#[allow(clippy::too_many_arguments)]
async fn exchange_authorization_code(
    client: &reqwest::Client,
    cfg: &OAuthProviderConfig,
    client_id_override: Option<&str>,
    resource: Option<&str>,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    state: Option<&str>,
) -> Result<TokenEndpointResponse, OAuthExchangeError> {
    let effective_client_id = client_id_override.unwrap_or(&cfg.client_id);
    let mut pairs: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", effective_client_id),
        ("code_verifier", code_verifier),
    ];
    if let Some(res) = resource {
        pairs.push(("resource", res));
    }
    if cfg.json_token_requests
        && let Some(st) = state
    {
        pairs.push(("state", st));
    }
    if let Some(secret) = cfg.client_secret.as_deref() {
        pairs.push(("client_secret", secret));
    }
    let redact: Vec<&str> = [
        Some(code),
        Some(code_verifier),
        cfg.client_secret.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut resp = post_token_request(client, cfg, pairs, &redact).await?;
    if let Some(cid) = client_id_override
        && !cid.trim().is_empty()
    {
        resp.extra.insert("client_id".to_owned(), cid.to_owned());
    }
    if let Some(res) = resource {
        resp.extra.insert("resource".to_owned(), res.to_owned());
    }
    Ok(resp)
}

async fn poll_device_code_token(
    client: &reqwest::Client,
    cfg: &OAuthProviderConfig,
    device_code: &str,
    user_code: Option<&str>,
) -> Result<TokenEndpointResponse, OAuthExchangeError> {
    let effective_client_id = cfg.device_client_id.as_deref().unwrap_or(&cfg.client_id);
    if cfg
        .device_auth_url
        .as_deref()
        .is_some_and(is_openai_deviceauth_endpoint)
        && let Some(device_token_url) = cfg.device_token_url.as_deref()
    {
        let validated_url = validate_upstream_url(device_token_url)
            .map_err(|e| OAuthExchangeError::Failed(sanitize_oauth_error(&e.to_string(), &[])))?;
        let resp = client
            .post(&validated_url)
            .timeout(OAUTH_HTTP_TIMEOUT)
            .header(header::ACCEPT, "application/json")
            .json(&json!({
                "device_auth_id": device_code,
                "user_code": user_code.unwrap_or_default(),
            }))
            .send()
            .await
            .map_err(|e| {
                OAuthExchangeError::Failed(sanitize_oauth_error(
                    &format!("device token poll failed: {e}"),
                    &[device_code],
                ))
            })?;
        let status = resp.status();
        if status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND {
            return Err(OAuthExchangeError::Pending { slow_down: false });
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(OAuthExchangeError::Pending { slow_down: true });
        }
        let body = read_bounded_body(resp)
            .await
            .map_err(OAuthExchangeError::Failed)?;
        if !status.is_success() {
            return Err(parse_oauth_error(status, &body, &[device_code]));
        }
        let val: Value = serde_json::from_slice(&body).map_err(|_| {
            OAuthExchangeError::Failed("OpenAI device token response was not valid JSON".to_owned())
        })?;
        let auth_code = val
            .get("authorization_code")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                OAuthExchangeError::Failed(
                    "OpenAI device token response missing authorization_code".to_owned(),
                )
            })?;
        let verifier = val
            .get("code_verifier")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                OAuthExchangeError::Failed(
                    "OpenAI device token response missing code_verifier".to_owned(),
                )
            })?;
        return exchange_authorization_code(
            client,
            cfg,
            Some(effective_client_id),
            None,
            auth_code,
            DEFAULT_CODEX_DEVICE_CALLBACK_URI,
            verifier,
            None,
        )
        .await;
    }

    let mut pairs: Vec<(&str, &str)> = vec![
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("device_code", device_code),
        ("client_id", effective_client_id),
    ];
    if let Some(secret) = cfg.client_secret.as_deref() {
        pairs.push(("client_secret", secret));
    }
    let redact: Vec<&str> = [Some(device_code), cfg.client_secret.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    let mut resp = post_token_request(client, cfg, pairs, &redact).await?;
    if !effective_client_id.trim().is_empty() {
        resp.extra
            .insert("client_id".to_owned(), effective_client_id.to_owned());
    }
    Ok(resp)
}

async fn request_device_code(
    client: &reqwest::Client,
    cfg: &OAuthProviderConfig,
) -> Result<DeviceCodeStartResponse, ApiError> {
    let raw_url = cfg.device_auth_url.as_deref().ok_or_else(|| {
        ApiError::bad_request("device code sign-in is not supported for this provider")
    })?;
    let device_url =
        validate_upstream_url(raw_url).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let effective_client_id = cfg.device_client_id.as_deref().unwrap_or(&cfg.client_id);

    let req = if is_openai_deviceauth_endpoint(&device_url) {
        client
            .post(&device_url)
            .timeout(OAUTH_HTTP_TIMEOUT)
            .header(header::ACCEPT, "application/json")
            .json(&json!({ "client_id": effective_client_id }))
    } else {
        let mut pairs: Vec<(&str, &str)> = vec![("client_id", effective_client_id)];
        if !cfg.scopes.trim().is_empty() {
            pairs.push(("scope", &cfg.scopes));
        }
        client
            .post(&device_url)
            .timeout(OAUTH_HTTP_TIMEOUT)
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(encode_form_body(&pairs))
    };
    let resp = req.send().await.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            sanitize_oauth_error(&format!("device authorization request failed: {e}"), &[]),
        )
    })?;

    let status = resp.status();
    if status.is_redirection() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "device authorization endpoint returned an unexpected redirect",
        ));
    }
    let body = read_bounded_body(resp)
        .await
        .map_err(|msg| ApiError::new(StatusCode::BAD_GATEWAY, msg))?;
    if !status.is_success() {
        let err = parse_oauth_error(status, &body, &[]);
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            err.message().to_owned(),
        ));
    }

    let val: Value = serde_json::from_slice(&body).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "device authorization endpoint returned invalid JSON",
        )
    })?;
    let device_code = val
        .get("device_code")
        .or_else(|| val.get("device_auth_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "device authorization response missing device_code",
            )
        })?;
    let user_code = val
        .get("user_code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "device authorization response missing user_code",
            )
        })?;
    let verification_uri = val
        .get("verification_uri_complete")
        .or_else(|| val.get("verification_uri"))
        .or_else(|| val.get("verification_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "https://auth.openai.com/codex/device".to_owned());
    let interval = val
        .get("interval")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(DEFAULT_DEVICE_POLL_INTERVAL_SEC)
        .min(MAX_DEVICE_POLL_INTERVAL_SEC);
    let expires_in = val
        .get("expires_in")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .unwrap_or(FLOW_TTL_SEC)
        .clamp(60, FLOW_TTL_SEC);

    Ok(DeviceCodeStartResponse {
        device_code,
        user_code,
        verification_uri,
        interval,
        expires_in,
    })
}

struct DeviceCodeStartResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval: u64,
    expires_in: i64,
}

// ---------------------------------------------------------------- persistence helpers

async fn persist_completed_oauth(
    s: &AppState,
    flow: &PendingAuthFlow,
    token_resp: TokenEndpointResponse,
    now: i64,
) -> Result<ProviderInstanceSummary, ApiError> {
    let provider = flow.snapshot.provider;
    let is_reconnect = flow.reconnect_instance_id.is_some();
    // Replace a session only after any in-flight rotation has finished saving.
    let _guard = match &flow.reconnect_instance_id {
        Some(id) => Some(s.oauth_refresh_locks.lock_for(id).lock_owned().await),
        None => None,
    };

    let existing = match flow.reconnect_instance_id.clone() {
        Some(target_id) => {
            let rec = s
                .db(move |st| st.get_provider_instance(&target_id))
                .await?
                .ok_or_else(|| ApiError::not_found("target provider instance no longer exists"))?;
            if rec.provider != provider {
                return Err(ApiError::bad_request(
                    "reconnect_instance_id belongs to a different provider",
                ));
            }
            Some(rec)
        }
        None => None,
    };

    let identity = extract_identity(
        provider,
        &token_resp,
        None,
        existing
            .as_ref()
            .and_then(|rec| rec.display_identity.as_deref()),
    );

    let instance_id = match &existing {
        Some(rec) => rec.id.clone(),
        None => {
            let uuid_simple = Uuid::new_v4().simple().to_string();
            let short_id = uuid_simple.get(..12).unwrap_or(&uuid_simple);
            format!("{}_{short_id}", provider_slug(provider))
        }
    };

    let expires_at = token_resp
        .expires_in
        .map(|secs| now.saturating_add(secs))
        .or(token_resp.expires_at);

    // A new sign-in starts a new session, regardless of any previous rejection.
    let mut extra = token_resp.extra;
    extra.remove(REFRESH_REJECTED);
    let payload = ProviderSecretPayload::OAuth {
        access_token: token_resp.access_token,
        refresh_token: token_resp.refresh_token,
        id_token: token_resp.id_token,
        account_id: identity.account_id,
        expires_at,
        extra,
    };

    let secrets = s.secrets.clone();
    let secret_id = instance_id.clone();
    tokio::task::spawn_blocking(move || secrets.put(provider, &secret_id, &payload))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "secret store write task failed");
            ApiError::internal()
        })?
        .map_err(|e| {
            tracing::error!(error = %e, instance_id = %instance_id, "failed to persist OAuth secret");
            ApiError::internal()
        })?;

    let default_label = match &identity.display_identity {
        Some(ident) => format!("{} ({ident})", provider_display_name(provider)),
        None => format!("{} Subscription", provider_display_name(provider)),
    };

    let rec = match existing {
        Some(prev) => ProviderInstanceRecord {
            id: prev.id,
            provider,
            label: flow.label.clone().unwrap_or(prev.label),
            display_name: prev.display_name,
            accent_color: prev.accent_color,
            auth_kind: AccountKind::OAuth,
            account_fingerprint: Some(identity.account_fingerprint),
            display_identity: identity.display_identity.or(prev.display_identity),
            priority: flow.priority.unwrap_or(prev.priority),
            enabled: prev.enabled,
            expires_at,
            cooldown_until: None,
            last_error: None,
            last_refreshed_at: Some(now),
            created_at: prev.created_at,
            updated_at: now,
        },
        None => ProviderInstanceRecord {
            id: instance_id.clone(),
            provider,
            label: flow.label.clone().unwrap_or(default_label),
            display_name: None,
            accent_color: None,
            auth_kind: AccountKind::OAuth,
            account_fingerprint: Some(identity.account_fingerprint),
            display_identity: identity.display_identity,
            priority: flow.priority.unwrap_or(DEFAULT_PROVIDER_PRIORITY),
            enabled: true,
            expires_at,
            cooldown_until: None,
            last_error: None,
            last_refreshed_at: Some(now),
            created_at: now,
            updated_at: now,
        },
    };

    let db_rec = rec.clone();
    if let Err(err) = s.db(move |st| st.upsert_provider_instance(&db_rec)).await {
        if !is_reconnect {
            let secrets = s.secrets.clone();
            let cleanup_id = instance_id.clone();
            let _ =
                tokio::task::spawn_blocking(move || secrets.delete(provider, &cleanup_id)).await;
        }
        return Err(err);
    }

    s.limits.forget(&rec.id);
    let summary = rec.summary(now);
    s.emit(
        "providers_updated",
        json!({
            "type": if is_reconnect { "provider_reconnected" } else { "provider_created" },
            "id": summary.id,
            "provider": summary.provider,
        }),
    );
    Ok(summary)
}

// ---------------------------------------------------------------- managed refresh broker

pub(super) fn codex_token_sharing(extra: &BTreeMap<String, String>) -> bool {
    extra
        .get("client_id")
        .is_some_and(|cid| cid.starts_with("oaiapp_"))
}

/// Terminal rejection belongs to the credential. A later quota report may
/// replace the public health message before the access token expires.
pub(super) fn renewal_rejected(extra: &BTreeMap<String, String>) -> bool {
    extra.contains_key(REFRESH_REJECTED)
}

pub(crate) fn managed_oauth_token_mode_and_id_token(
    provider: AgentCli,
    extra: &BTreeMap<String, String>,
    id_token: Option<String>,
) -> (Option<String>, Option<String>) {
    match provider {
        AgentCli::Codex => {
            if codex_token_sharing(extra) {
                (Some("openai_token_sharing".to_owned()), None)
            } else {
                (Some("chatgpt_auth_json".to_owned()), id_token)
            }
        }
        AgentCli::Claude | AgentCli::Antigravity => (None, None),
    }
}

/// Run a health check at startup and once a minute thereafter. The timer only
/// reads public metadata unless an enabled connection has a known, due expiry.
pub(crate) async fn renewal_loop(state: AppState, interval: Duration) {
    let mut shutdown = state.shutdown.subscribe();
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.wait_for(|stop| *stop) => break,
            _ = timer.tick() => {}
        }
        // Don't cancel a rotation between receiving and persisting a new token.
        renew_due(&state).await;
    }
}

fn renewal_due(rec: &ProviderInstanceRecord, now: i64) -> bool {
    rec.enabled
        && rec.auth_kind == AccountKind::OAuth
        && rec
            .expires_at
            .is_some_and(|exp| exp <= now.saturating_add(refresh_window_sec(rec.provider)))
        && !(rec.last_error.is_some()
            && rec.cooldown_until.is_none_or(|until| until <= now)
            && rec
                .last_refreshed_at
                .is_some_and(|at| now.saturating_sub(at) < RENEWAL_RETRY_SEC))
}

pub(crate) async fn renew_due(s: &AppState) {
    if s.is_draining() || *s.shutdown.borrow() {
        return;
    }
    let Ok(instances) = s.db(|st| st.list_provider_instances()).await else {
        tracing::warn!("could not list managed connections for OAuth renewal");
        return;
    };
    let now = now_epoch();
    // A slow provider must not hold up the other accounts. Only one sweep runs at a time.
    stream::iter(instances.into_iter().filter(|rec| renewal_due(rec, now)))
        .for_each_concurrent(4, |rec| async move {
            if *s.shutdown.borrow() || s.is_draining() {
                return;
            }
            let Ok(_guard) = s.oauth_refresh_locks.lock_for(&rec.id).try_lock_owned() else {
                return;
            };
            // A reconnect, manual check, disable or delete may have won the lock.
            let Ok(Some(rec)) = s.db(move |st| st.get_provider_instance(&rec.id)).await else {
                return;
            };
            if !renewal_due(&rec, now_epoch()) {
                return;
            }
            let payload = match read_oauth_secret(s, &rec).await {
                Ok(payload) => payload,
                Err(_) => {
                    tracing::warn!(provider = ?rec.provider, "could not read credentials for OAuth renewal");
                    return;
                }
            };
            let ProviderSecretPayload::OAuth { refresh_token: Some(token), extra, .. } = &payload else {
                return;
            };
            if token.trim().is_empty() || renewal_rejected(extra) {
                return;
            }
            if refresh_locked(s, &rec, payload, now).await.is_err() {
                tracing::warn!(provider = ?rec.provider, "background OAuth renewal failed");
            }
        })
        .await;
}

pub(crate) struct RefreshedOAuthToken {
    pub(crate) renewed: bool,
    pub(crate) access_token: String,
    pub(crate) id_token: Option<String>,
    pub(crate) account_id: Option<String>,
    pub(crate) email: Option<String>,
    pub(crate) token_mode: Option<String>,
    pub(crate) expires_at: Option<i64>,
}

/// Refresh an OAuth provider instance under a per-instance async lock so concurrent
/// worker lease grants refresh an expiring token at most once.
pub(crate) async fn ensure_fresh_oauth_token(
    s: &AppState,
    rec: &ProviderInstanceRecord,
    initial_now: i64,
) -> Result<RefreshedOAuthToken, String> {
    let lock = s.oauth_refresh_locks.lock_for(&rec.id);
    let _guard = lock.lock().await;

    let id = rec.id.clone();
    let latest = s
        .db(move |st| st.get_provider_instance(&id))
        .await
        .map_err(|_| "could not read the OAuth connection".to_owned())?
        .ok_or_else(|| "OAuth connection no longer exists".to_owned())?;
    let payload = read_oauth_secret(s, &latest).await?;
    refresh_locked(s, &latest, payload, initial_now).await
}

// Always read after acquiring the session lock, including when a lease raced
// a scheduled renewal. A provider may rotate a refresh token on every use.
pub(super) async fn read_oauth_secret(
    s: &AppState,
    rec: &ProviderInstanceRecord,
) -> Result<ProviderSecretPayload, String> {
    let secrets = s.secrets.clone();
    let secret_id = rec.id.clone();
    let provider = rec.provider;
    tokio::task::spawn_blocking(move || secrets.get(provider, &secret_id))
        .await
        .map_err(|_| "secret store read task failed".to_owned())?
        .map_err(|_| "failed to load OAuth credentials from secret store".to_owned())?
        .ok_or_else(|| "OAuth credentials missing from secret store".to_owned())
}

async fn save_rotation(
    s: &AppState,
    rec: &ProviderInstanceRecord,
    payload: ProviderSecretPayload,
) -> Result<(), String> {
    let secrets = s.secrets.clone();
    let id = rec.id.clone();
    let provider = rec.provider;
    tokio::task::spawn_blocking(move || secrets.put(provider, &id, &payload))
        .await
        .map_err(|_| "secret store write task failed".to_owned())?
        .map_err(|_| "failed to persist refreshed OAuth secret".to_owned())
}

async fn publish_renewal(
    s: &AppState,
    rec: &ProviderInstanceRecord,
    expires_at: Option<i64>,
    now: i64,
    identity: Option<ExtractedIdentity>,
) -> Result<(), String> {
    let id = rec.id.clone();
    let updated = s
        .db(move |st| {
            st.record_oauth_renewal(
                &id,
                expires_at,
                now,
                identity.as_ref().map(|v| v.account_fingerprint.as_str()),
                identity
                    .as_ref()
                    .and_then(|v| v.display_identity.as_deref()),
            )
        })
        .await;
    if !matches!(updated, Ok(true)) {
        return Err("Failed to update OAuth metadata after renewal".to_owned());
    }
    s.limits.forget(&rec.id);
    s.emit(
        "providers_updated",
        json!({
            "type": "provider_refreshed",
            "id": rec.id,
            "provider": rec.provider,
        }),
    );
    Ok(())
}

/// Callers hold the per-instance lock through both secret and metadata writes.
pub(super) async fn refresh_locked(
    s: &AppState,
    rec: &ProviderInstanceRecord,
    payload: ProviderSecretPayload,
    initial_now: i64,
) -> Result<RefreshedOAuthToken, String> {
    let ProviderSecretPayload::OAuth {
        access_token,
        refresh_token,
        id_token,
        account_id,
        expires_at,
        extra,
    } = payload
    else {
        return Err("OAuth credentials missing from secret store".to_owned());
    };
    let provider = rec.provider;
    let now = now_epoch().max(initial_now);
    if renewal_rejected(&extra) {
        return Err(RECONNECT_REQUIRED.to_owned());
    }
    let current = || {
        let (token_mode, grant_id_token) =
            managed_oauth_token_mode_and_id_token(provider, &extra, id_token.clone());
        RefreshedOAuthToken {
            renewed: false,
            access_token: access_token.clone(),
            id_token: grant_id_token,
            account_id: account_id.clone(),
            email: rec.display_identity.clone(),
            token_mode,
            expires_at,
        }
    };
    if expires_at.is_some_and(|exp| exp > now.saturating_add(refresh_window_sec(rec.provider))) {
        // Recover from a restart after the secret was rotated but before its
        // metadata was updated. Never exchange the already-rotated token again.
        if rec.expires_at != expires_at {
            publish_renewal(s, rec, expires_at, now, None).await?;
        }
        return Ok(current());
    }
    if extra
        .get("earliest_refresh_at")
        .and_then(|v| v.parse::<i64>().ok())
        .is_some_and(|earliest| earliest > now)
    {
        return if expires_at.is_some_and(|exp| exp > now) {
            Ok(current())
        } else {
            Err("The provider does not allow renewal yet. Try again shortly.".to_owned())
        };
    }
    let Some(current_refresh_token) = refresh_token.as_deref().filter(|t| !t.trim().is_empty())
    else {
        if expires_at.is_some_and(|exp| exp <= now) {
            let msg = "OAuth access token expired and no refresh token is stored".to_owned();
            record_refresh_error(s, &rec.id, &msg, now).await;
            return Err(msg);
        }
        return Ok(current());
    };

    let Some(cfg) = s.oauth_configs.get(provider) else {
        let msg = "OAuth configuration missing for provider".to_owned();
        record_refresh_error(s, &rec.id, &msg, now).await;
        return Err(msg);
    };
    let redact: Vec<&str> = [
        Some(current_refresh_token),
        Some(access_token.as_str()),
        cfg.client_secret.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();

    // CLI sign-ins belong to the native client. A direct Google exchange with
    // only the captured public client ID fails with a missing client secret.
    let exchange =
        if provider == AgentCli::Antigravity && cfg.use_cli_login && cfg.client_secret.is_none() {
            antigravity::renew(s, &access_token, expires_at, current_refresh_token).await
        } else {
            let effective_client_id = extra
                .get("client_id")
                .map(String::as_str)
                .filter(|id| !id.trim().is_empty())
                .unwrap_or(&cfg.client_id);
            if effective_client_id.trim().is_empty()
                || effective_client_id == DEFAULT_CODEX_DYNAMIC_CLIENT_ID
            {
                if expires_at.is_some_and(|exp| exp > now) {
                    return Ok(current());
                }
                let msg = "OAuth token expired. Reconnect this account in Settings.".to_owned();
                record_refresh_error(s, &rec.id, &msg, now).await;
                return Err(msg);
            }

            let client = match s.relay_client() {
                Ok(c) => c,
                Err(_) => {
                    let msg = "OAuth HTTP client unavailable".to_owned();
                    record_refresh_error(s, &rec.id, &msg, now).await;
                    return Err(msg);
                }
            };

            let mut pairs: Vec<(&str, &str)> = vec![
                ("grant_type", "refresh_token"),
                ("refresh_token", current_refresh_token),
                ("client_id", effective_client_id),
            ];
            if let Some(resource) = extra.get("resource").map(String::as_str).or_else(|| {
                (provider == AgentCli::Codex && effective_client_id.starts_with("oaiapp_"))
                    .then_some(cfg.resource.as_deref())
                    .flatten()
            }) {
                pairs.push(("resource", resource));
            }
            if let Some(secret) = cfg.client_secret.as_deref() {
                pairs.push(("client_secret", secret));
            }
            post_token_request(client, cfg, pairs, &redact).await
        };
    let token_resp = match exchange {
        Ok(resp) => resp,
        Err(OAuthExchangeError::Temporary(_))
            if expires_at.is_some_and(|exp| exp > now_epoch().max(now)) =>
        {
            // A temporary outage does not invalidate the existing access token.
            return Ok(current());
        }
        Err(err) => {
            let sanitized = match err {
                OAuthExchangeError::InvalidGrant(_) => {
                    // Tie a terminal rejection to the credential, not to a quota
                    // message or a mutable health field on the public record.
                    let mut extra = extra;
                    extra.insert(REFRESH_REJECTED.into(), "true".into());
                    let rejected = ProviderSecretPayload::OAuth {
                        access_token,
                        refresh_token,
                        id_token,
                        account_id,
                        expires_at,
                        extra,
                    };
                    save_rotation(s, rec, rejected).await?;
                    // Detach any in-flight poll and remove cached reset actions.
                    s.limits.forget(&rec.id);
                    RECONNECT_REQUIRED.to_owned()
                }
                _ => sanitize_oauth_error(err.message(), &redact),
            };
            record_refresh_error(s, &rec.id, &sanitized, now).await;
            return Err(sanitized);
        }
    };

    let identity = extract_identity(
        provider,
        &token_resp,
        account_id.as_deref(),
        rec.display_identity.as_deref(),
    );
    let new_expires_at = token_resp
        .expires_in
        .map(|secs| now.saturating_add(secs))
        .or(token_resp.expires_at);
    let mut merged_extra = extra;
    merged_extra.remove("earliest_refresh_at");
    for (k, v) in token_resp.extra {
        merged_extra.insert(k, v);
    }
    let new_access_token = token_resp.access_token;
    let new_refresh_token = token_resp.refresh_token.or(refresh_token);
    let new_id_token = token_resp.id_token.or(id_token);
    let new_account_id = identity.account_id.clone().or(account_id);
    let (token_mode, grant_id_token) =
        managed_oauth_token_mode_and_id_token(provider, &merged_extra, new_id_token.clone());

    let updated_payload = ProviderSecretPayload::OAuth {
        access_token: new_access_token.clone(),
        refresh_token: new_refresh_token,
        id_token: new_id_token,
        account_id: new_account_id.clone(),
        expires_at: new_expires_at,
        extra: merged_extra,
    };

    if let Err(err) = save_rotation(s, rec, updated_payload).await {
        record_refresh_error(s, &rec.id, &err, now).await;
        return Err(err);
    }
    let email_out = identity
        .email
        .clone()
        .or_else(|| identity.display_identity.clone());
    publish_renewal(s, rec, new_expires_at, now, Some(identity)).await?;

    Ok(RefreshedOAuthToken {
        renewed: true,
        access_token: new_access_token,
        id_token: grant_id_token,
        account_id: new_account_id,
        email: email_out,
        token_mode,
        expires_at: new_expires_at,
    })
}

async fn record_refresh_error(s: &AppState, instance_id: &str, message: &str, now: i64) {
    let id = instance_id.to_owned();
    let msg = sanitize_reason(Some(message));
    let _ = s
        .db(move |st| st.record_provider_health(&id, msg.as_deref(), now, false))
        .await;
    s.emit(
        "providers_updated",
        json!({
            "type": "provider_error",
            "id": instance_id,
        }),
    );
}

// ---------------------------------------------------------------- HTTP handlers

pub(crate) async fn start(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<StartProviderAuthRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let label = req.label.as_deref().map(validate_label).transpose()?;
    if let Some(ref reconnect_id) = req.reconnect_instance_id {
        validate_instance_id(reconnect_id)?;
        let lookup_id = reconnect_id.clone();
        let existing = s
            .db(move |st| st.get_provider_instance(&lookup_id))
            .await?
            .ok_or_else(|| ApiError::not_found("reconnect_instance_id not found"))?;
        if existing.provider != req.provider {
            return Err(ApiError::bad_request(
                "reconnect_instance_id belongs to a different provider",
            ));
        }
    }

    // Validate callback_base_url eagerly whenever provided so non-http(s) schemes are rejected.
    if let Some(raw_cb) = req
        .callback_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_callback_base_url(raw_cb)?;
    }

    let cfg = s
        .oauth_configs
        .get(req.provider)
        .ok_or_else(|| ApiError::bad_request("OAuth is not configured for this provider"))?;
    let method = req.method.unwrap_or(cfg.default_method);
    if !cfg.use_cli_login
        && cfg.client_id.trim().is_empty()
        && (method != ProviderAuthMethod::OAuthDeviceCode
            || cfg
                .device_client_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty()))
    {
        return Err(ApiError::bad_request(format!(
            "OAuth client_id is not configured for {}; set FACTORY_OAUTH_{}_CLIENT_ID",
            provider_display_name(req.provider),
            provider_slug(req.provider).to_ascii_uppercase()
        )));
    }

    let now = now_epoch();
    let flow_id = format!("flow_{}", Uuid::new_v4().simple());
    let mut pending_loopback: Option<(tokio::net::TcpListener, watch::Receiver<bool>, String)> =
        None;

    let flow = match method {
        ProviderAuthMethod::OAuthDeviceCode => {
            if !cfg.supports_device_code || cfg.device_auth_url.is_none() {
                return Err(ApiError::bad_request(format!(
                    "device code sign-in is not supported for {}",
                    provider_display_name(req.provider)
                )));
            }
            let client = s.relay_client()?;
            let started = request_device_code(client, cfg).await?;
            let expires_at = now.saturating_add(started.expires_in);
            let snapshot = ProviderAuthFlowSnapshot {
                flow_id: flow_id.clone(),
                provider: req.provider,
                method,
                status: ProviderAuthFlowStatus::PendingDeviceCode,
                auth_url: None,
                verification_uri: Some(started.verification_uri),
                user_code: Some(started.user_code.clone()),
                poll_interval_sec: Some(started.interval),
                instructions: Some(format!(
                    "Open the verification page and enter the code to connect {}. Factory will complete sign-in automatically once authorized.",
                    provider_display_name(req.provider)
                )),
                expires_at,
                instance: None,
                error: None,
            };
            PendingAuthFlow {
                flow_id,
                created_seq: 0,
                state: None,
                code_verifier: None,
                redirect_uri: None,
                device_code: Some(started.device_code),
                device_user_code: Some(started.user_code),
                dynamic_agent_client: false,
                resource: None,
                cli_session: None,
                worker_delegated: false,
                assigned_worker_id: None,
                submitted_code: None,
                captured_client_id: None,
                worker_result_in_flight: false,
                url_ready: None,
                result_ready: None,
                loopback_shutdown: None,
                last_poll_at: None,
                exchanging: false,
                label,
                priority: req.priority,
                reconnect_instance_id: req.reconnect_instance_id,
                terminal_at: None,
                snapshot,
            }
        }
        ProviderAuthMethod::OAuthPkce | ProviderAuthMethod::OAuthCodePaste if cfg.use_cli_login => {
            match start_cli_login(req.provider, cfg).await {
                Ok((auth_url, cli_session)) => {
                    let expires_at = now.saturating_add(FLOW_TTL_SEC);
                    let snapshot = ProviderAuthFlowSnapshot {
                        flow_id: flow_id.clone(),
                        provider: req.provider,
                        method: ProviderAuthMethod::OAuthCodePaste,
                        status: ProviderAuthFlowStatus::PendingCodePaste,
                        auth_url: Some(auth_url),
                        verification_uri: None,
                        user_code: None,
                        poll_interval_sec: None,
                        instructions: Some(cli_login_paste_instructions(req.provider).to_owned()),
                        expires_at,
                        instance: None,
                        error: None,
                    };
                    PendingAuthFlow {
                        flow_id,
                        created_seq: 0,
                        state: None,
                        code_verifier: None,
                        redirect_uri: None,
                        device_code: None,
                        device_user_code: None,
                        dynamic_agent_client: false,
                        resource: None,
                        cli_session: Some(Arc::new(tokio::sync::Mutex::new(Some(cli_session)))),
                        worker_delegated: false,
                        assigned_worker_id: None,
                        submitted_code: None,
                        captured_client_id: None,
                        worker_result_in_flight: false,
                        url_ready: None,
                        result_ready: None,
                        loopback_shutdown: None,
                        last_poll_at: None,
                        exchanging: false,
                        label,
                        priority: req.priority,
                        reconnect_instance_id: req.reconnect_instance_id,
                        terminal_at: None,
                        snapshot,
                    }
                }
                Err(CliLoginStartError::Other(err)) => return Err(err),
                Err(CliLoginStartError::BinaryNotFound) => {
                    let (stale, offline) = worker_thresholds(s.lease_ttl_sec());
                    let workers = s.db(move |st| st.workers(stale, offline)).await?;
                    let has_online_worker = workers
                        .iter()
                        .any(|worker| worker.status == WorkerStatus::Online);
                    if !has_online_worker {
                        let bin = req.provider.binary();
                        return Err(ApiError::bad_request(format!(
                            "The '{bin}' CLI is not installed on the Coordinator and no online workers are connected. Start a Factory worker with '{bin}' installed, or connect via API key."
                        )));
                    }

                    let url_ready = Arc::new(Notify::new());
                    let result_ready = Arc::new(Notify::new());
                    let expires_at = now.saturating_add(FLOW_TTL_SEC);
                    let initial_snapshot = ProviderAuthFlowSnapshot {
                        flow_id: flow_id.clone(),
                        provider: req.provider,
                        method: ProviderAuthMethod::OAuthCodePaste,
                        status: ProviderAuthFlowStatus::PendingBrowser,
                        auth_url: None,
                        verification_uri: None,
                        user_code: None,
                        poll_interval_sec: None,
                        instructions: Some("Starting sign-in via a connected worker…".to_owned()),
                        expires_at,
                        instance: None,
                        error: None,
                    };
                    let flow = PendingAuthFlow {
                        flow_id: flow_id.clone(),
                        created_seq: 0,
                        state: None,
                        code_verifier: None,
                        redirect_uri: None,
                        device_code: None,
                        device_user_code: None,
                        dynamic_agent_client: false,
                        resource: None,
                        cli_session: None,
                        worker_delegated: true,
                        assigned_worker_id: None,
                        submitted_code: None,
                        captured_client_id: None,
                        worker_result_in_flight: false,
                        url_ready: Some(url_ready.clone()),
                        result_ready: Some(result_ready),
                        loopback_shutdown: None,
                        last_poll_at: None,
                        exchanging: false,
                        label,
                        priority: req.priority,
                        reconnect_instance_id: req.reconnect_instance_id,
                        terminal_at: None,
                        snapshot: initial_snapshot.clone(),
                    };

                    s.auth_flows.insert(flow, now)?;

                    let deadline = tokio::time::Instant::now() + WORKER_AUTH_URL_WAIT;
                    let snapshot = loop {
                        let notified = url_ready.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();

                        if let Some(snap) = s.auth_flows.get_snapshot(&flow_id, now_epoch())
                            && (snap.auth_url.is_some()
                                || matches!(
                                    snap.status,
                                    ProviderAuthFlowStatus::Completed
                                        | ProviderAuthFlowStatus::Failed
                                        | ProviderAuthFlowStatus::Expired
                                ))
                        {
                            break snap;
                        }

                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero()
                            || tokio::time::timeout(remaining, notified).await.is_err()
                        {
                            break s
                                .auth_flows
                                .get_snapshot(&flow_id, now_epoch())
                                .unwrap_or(initial_snapshot);
                        }
                    };
                    return Ok((StatusCode::CREATED, Json(json!({ "flow": snapshot }))));
                }
            }
        }
        ProviderAuthMethod::OAuthPkce | ProviderAuthMethod::OAuthCodePaste => {
            let dynamic_codex = is_codex_dynamic_agent_client(req.provider, cfg);
            let mut loopback_shutdown: Option<Arc<watch::Sender<bool>>> = None;
            let redirect_uri = if dynamic_codex {
                if let Some(explicit) = cfg.default_redirect_uri.clone() {
                    explicit
                } else if is_loopback_request(req.callback_base_url.as_deref(), &headers) {
                    match tokio::net::TcpListener::bind("127.0.0.1:0").await {
                        Ok(listener) => match listener.local_addr() {
                            Ok(addr) => {
                                let (tx, rx) = watch::channel(false);
                                loopback_shutdown = Some(Arc::new(tx));
                                pending_loopback = Some((listener, rx, flow_id.clone()));
                                format!("http://127.0.0.1:{}/auth/callback", addr.port())
                            }
                            Err(_) => ephemeral_loopback_callback_uri(),
                        },
                        Err(_) => ephemeral_loopback_callback_uri(),
                    }
                } else {
                    ephemeral_loopback_callback_uri()
                }
            } else {
                match (method, cfg.default_redirect_uri.as_deref()) {
                    (ProviderAuthMethod::OAuthCodePaste, Some(default_uri)) => {
                        default_uri.to_owned()
                    }
                    _ => resolve_callback_url(req.callback_base_url.as_deref(), &headers)?,
                }
            };
            let state_nonce = random_url_token();
            let code_verifier = random_url_token();
            let oidc_nonce = dynamic_codex.then(random_url_token);
            let auth_url = build_authorize_url(
                req.provider,
                cfg,
                method,
                &redirect_uri,
                &state_nonce,
                &code_verifier,
                oidc_nonce.as_deref(),
            )?;
            let expires_at = now.saturating_add(FLOW_TTL_SEC);
            let (effective_method, status, instructions) = if dynamic_codex {
                if pending_loopback.is_some() {
                    (
                        ProviderAuthMethod::OAuthPkce,
                        ProviderAuthFlowStatus::PendingBrowser,
                        "Sign in with ChatGPT in the opened tab. Factory will detect the sign-in automatically once you approve, or you can paste the callback URL below.".to_owned(),
                    )
                } else {
                    (
                        ProviderAuthMethod::OAuthCodePaste,
                        ProviderAuthFlowStatus::PendingCodePaste,
                        "Sign in with ChatGPT in the opened tab. After authorizing, your browser will redirect to http://127.0.0.1:.../auth/callback?... (it may show 'Unable to connect'). Copy that full URL from your browser's address bar and paste it below.".to_owned(),
                    )
                }
            } else {
                match method {
                    ProviderAuthMethod::OAuthPkce => (
                        method,
                        ProviderAuthFlowStatus::PendingBrowser,
                        format!(
                            "Open the sign-in link in your browser to authorize {}. Your browser will redirect back automatically, or you can paste the callback URL or authorization code below.",
                            provider_display_name(req.provider)
                        ),
                    ),
                    ProviderAuthMethod::OAuthCodePaste => (
                        method,
                        ProviderAuthFlowStatus::PendingCodePaste,
                        format!(
                            "Open the sign-in link in your browser, authorize {}, and paste the authorization code or callback URL below to finish connecting.",
                            provider_display_name(req.provider)
                        ),
                    ),
                    ProviderAuthMethod::OAuthDeviceCode => (
                        method,
                        ProviderAuthFlowStatus::PendingDeviceCode,
                        String::new(),
                    ),
                }
            };
            let snapshot = ProviderAuthFlowSnapshot {
                flow_id: flow_id.clone(),
                provider: req.provider,
                method: effective_method,
                status,
                auth_url: Some(auth_url),
                verification_uri: None,
                user_code: None,
                poll_interval_sec: None,
                instructions: Some(instructions),
                expires_at,
                instance: None,
                error: None,
            };
            PendingAuthFlow {
                flow_id,
                created_seq: 0,
                state: Some(state_nonce),
                code_verifier: Some(code_verifier),
                redirect_uri: Some(redirect_uri),
                device_code: None,
                device_user_code: None,
                dynamic_agent_client: dynamic_codex,
                resource: cfg.resource.clone(),
                cli_session: None,
                worker_delegated: false,
                assigned_worker_id: None,
                submitted_code: None,
                captured_client_id: None,
                worker_result_in_flight: false,
                url_ready: None,
                result_ready: None,
                loopback_shutdown,
                last_poll_at: None,
                exchanging: false,
                label,
                priority: req.priority,
                reconnect_instance_id: req.reconnect_instance_id,
                terminal_at: None,
                snapshot,
            }
        }
    };

    let snapshot = flow.snapshot.clone();
    s.auth_flows.insert(flow, now)?;
    if let Some((listener, mut flow_stop, target_flow_id)) = pending_loopback {
        let state = s.clone();
        let mut server_stop = s.shutdown.subscribe();
        tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/auth/callback",
                axum::routing::get(move |Query(query): Query<OAuthCallbackQuery>| {
                    let st = state.clone();
                    let fid = target_flow_id.clone();
                    async move { handle_oauth_callback(st, query, Some(&fid)).await }
                }),
            );
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    tokio::select! {
                        _ = flow_stop.wait_for(|v| *v) => {}
                        _ = server_stop.wait_for(|v| *v) => {}
                        _ = tokio::time::sleep(Duration::from_secs(FLOW_TTL_SEC as u64 + 5)) => {}
                    }
                })
                .await;
        });
    }
    Ok((StatusCode::CREATED, Json(json!({ "flow": snapshot }))))
}

pub(crate) async fn status(
    State(s): State<AppState>,
    Path(flow_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !valid_flow_id(&flow_id) {
        return Err(ApiError::bad_request("invalid OAuth flow_id"));
    }
    let now = now_epoch();
    let action = s
        .auth_flows
        .try_begin_device_poll(&flow_id, now, Instant::now())?;
    let flow = match action {
        DevicePollAction::ReturnSnapshot(snap) => {
            return Ok(Json(json!({ "flow": snap })));
        }
        DevicePollAction::PollUpstream(flow) => flow,
    };

    // The browser can disconnect after the provider has consumed a single-use
    // code. Let the claimed poll finish and publish its result independently
    // so a later status request can resume without exchanging the code twice.
    let snap = tokio::spawn(finish_device_poll(s, *flow))
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(json!({ "flow": snap })))
}

async fn finish_device_poll(s: AppState, flow: PendingAuthFlow) -> ProviderAuthFlowSnapshot {
    let id = &flow.flow_id;
    let result = match (
        s.oauth_configs.get(flow.snapshot.provider),
        flow.device_code.as_deref(),
        s.relay_client(),
    ) {
        (Some(cfg), Some(code), Ok(client)) => {
            poll_device_code_token(client, cfg, code, flow.device_user_code.as_deref()).await
        }
        (_, _, Err(err)) => Err(OAuthExchangeError::Failed(err.1)),
        _ => Err(OAuthExchangeError::Failed(
            "Device sign-in is missing its OAuth configuration or code".to_owned(),
        )),
    };

    let now = now_epoch();
    match result {
        Ok(token) => match persist_completed_oauth(&s, &flow, token, now).await {
            Ok(summary) => s.auth_flows.mark_completed(id, summary, now),
            Err(err) => s.auth_flows.mark_failed(id, err.1, false, now),
        },
        Err(OAuthExchangeError::Pending { slow_down }) => {
            s.auth_flows.finish_device_pending(id, slow_down)
        }
        Err(OAuthExchangeError::Expired(msg)) => s.auth_flows.mark_failed(id, msg, true, now),
        Err(
            OAuthExchangeError::Denied(msg)
            | OAuthExchangeError::Failed(msg)
            | OAuthExchangeError::Temporary(msg)
            | OAuthExchangeError::InvalidGrant(msg),
        ) => s.auth_flows.mark_failed(id, msg, false, now),
    }
    .unwrap_or(flow.snapshot)
}

pub(crate) async fn complete(
    State(s): State<AppState>,
    Path(flow_id): Path<String>,
    Json(req): Json<CompleteProviderAuthRequest>,
) -> Result<Json<Value>, ApiError> {
    if !valid_flow_id(&flow_id) {
        return Err(ApiError::bad_request("invalid OAuth flow_id"));
    }
    let now = now_epoch();

    if let Some(result_ready) =
        s.auth_flows
            .try_begin_worker_code_submission(&flow_id, &req.code_or_url, now)?
    {
        let deadline = tokio::time::Instant::now() + CLI_LOGIN_COMPLETE_TIMEOUT;
        loop {
            let notified = result_ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let Some(snap) = s.auth_flows.get_snapshot(&flow_id, now_epoch()) else {
                return Err(ApiError::not_found("OAuth flow not found"));
            };
            match snap.status {
                ProviderAuthFlowStatus::Completed => {
                    return Ok(Json(json!({ "flow": snap })));
                }
                ProviderAuthFlowStatus::Failed => {
                    let msg = snap
                        .error
                        .unwrap_or_else(|| "worker CLI sign-in failed".to_owned());
                    return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg));
                }
                ProviderAuthFlowStatus::Expired => {
                    return Err(ApiError::bad_request("OAuth flow has expired"));
                }
                _ => {}
            }

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, notified).await.is_err() {
                if let Some(snap) = s.auth_flows.get_snapshot(&flow_id, now_epoch()) {
                    match snap.status {
                        ProviderAuthFlowStatus::Completed => {
                            return Ok(Json(json!({ "flow": snap })));
                        }
                        ProviderAuthFlowStatus::Failed => {
                            let msg = snap
                                .error
                                .unwrap_or_else(|| "worker CLI sign-in failed".to_owned());
                            return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg));
                        }
                        ProviderAuthFlowStatus::Expired => {
                            return Err(ApiError::bad_request("OAuth flow has expired"));
                        }
                        _ => {}
                    }
                }
                let msg = "timed out waiting for connected worker to finish sign-in".to_owned();
                s.auth_flows
                    .mark_failed(&flow_id, msg.clone(), false, now_epoch());
                return Err(ApiError::new(StatusCode::GATEWAY_TIMEOUT, msg));
            }
        }
    }

    let parsed_http_input = parse_oauth_callback_input(&req.code_or_url);
    let pasted_state = parsed_http_input
        .as_ref()
        .ok()
        .and_then(|(_, st)| st.as_deref());
    let flow = s
        .auth_flows
        .begin_code_exchange_by_flow_id(&flow_id, pasted_state, now)?;

    let token_resp = if let Some(cli_arc) = flow.cli_session.clone() {
        let maybe_session = {
            let mut guard = cli_arc.lock().await;
            guard.take()
        };
        let Some(mut session) = maybe_session else {
            let msg = "CLI sign-in session is no longer active; start sign-in again".to_owned();
            s.auth_flows
                .mark_failed(&flow_id, msg.clone(), false, now_epoch());
            return Err(ApiError::new(StatusCode::CONFLICT, msg));
        };
        match complete_cli_login(&mut session, &req.code_or_url).await {
            Ok(resp) => resp,
            Err(api_err) => {
                s.auth_flows
                    .mark_failed(&flow_id, api_err.1.clone(), false, now_epoch());
                return Err(api_err);
            }
        }
    } else {
        let (code, _) = match parsed_http_input {
            Ok(parsed) => parsed,
            Err(err) => {
                s.auth_flows.cancel_code_exchange(&flow_id);
                return Err(ApiError::bad_request(err));
            }
        };
        let Some(cfg) = s.oauth_configs.get(flow.snapshot.provider) else {
            s.auth_flows.mark_failed(
                &flow_id,
                "OAuth configuration missing".to_owned(),
                false,
                now,
            );
            return Err(ApiError::bad_request("OAuth configuration missing"));
        };
        let (Some(code_verifier), Some(redirect_uri)) =
            (flow.code_verifier.as_deref(), flow.redirect_uri.as_deref())
        else {
            s.auth_flows.mark_failed(
                &flow_id,
                "OAuth PKCE parameters missing".to_owned(),
                false,
                now,
            );
            return Err(ApiError::internal());
        };
        let dynamic_client_id = if flow.dynamic_agent_client {
            match extract_callback_client_id(&req.code_or_url) {
                Some(cid) if cid.starts_with("oaiapp_") => Some(cid),
                _ => {
                    s.auth_flows.cancel_code_exchange(&flow_id);
                    return Err(ApiError::bad_request(
                        "Paste the full redirect URL from your browser's address bar (including code, state, and client_id=oaiapp_...).",
                    ));
                }
            }
        } else {
            None
        };
        let client = s.relay_client()?;

        match exchange_authorization_code(
            client,
            cfg,
            dynamic_client_id.as_deref(),
            flow.resource.as_deref(),
            &code,
            redirect_uri,
            code_verifier,
            flow.state.as_deref(),
        )
        .await
        {
            Ok(resp) => resp,
            Err(err) => {
                let msg = err.message().to_owned();
                s.auth_flows
                    .mark_failed(&flow_id, msg.clone(), false, now_epoch());
                return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg));
            }
        }
    };

    let done_now = now_epoch();
    match persist_completed_oauth(&s, &flow, token_resp, done_now).await {
        Ok(summary) => {
            let snap = s
                .auth_flows
                .mark_completed(&flow_id, summary, done_now)
                .or_else(|| s.auth_flows.get_snapshot(&flow_id, done_now))
                .unwrap_or(flow.snapshot);
            Ok(Json(json!({ "flow": snap })))
        }
        Err(api_err) => {
            s.auth_flows
                .mark_failed(&flow_id, api_err.1.clone(), false, done_now);
            Err(api_err)
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct OAuthCallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

fn callback_html_response(
    status: StatusCode,
    ok: bool,
    title: &str,
    heading: &str,
    body_text: &str,
    detail: Option<&str>,
) -> Response {
    let badge_bg = if ok { "#16a34a" } else { "#dc2626" };
    let badge_label = if ok { "Connected" } else { "Sign-In Failed" };
    let detail_block = match detail.map(str::trim).filter(|d| !d.is_empty()) {
        Some(text) => format!("<p class=\"detail\">{}</p>", html_escape(text)),
        None => String::new(),
    };
    let html = format!(
        "<!doctype html>\
<html lang=\"en\">\
<head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{title}</title>\
<style>\
:root{{color-scheme:light dark;}}\
body{{margin:0;min-height:100vh;display:grid;place-items:center;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;background:#0a0a0b;color:#f4f4f5;padding:24px;}}\
@media(prefers-color-scheme:light){{body{{background:#fafafa;color:#18181b;}}.card{{background:#ffffff;border-color:#e4e4e7;}}.muted{{color:#52525b;}}.detail{{background:#f4f4f5;color:#27272a;}}}}\
.card{{max-width:440px;width:100%;background:#141417;border:1px solid #27272a;border-radius:14px;padding:28px;box-shadow:0 12px 32px rgba(0,0,0,.22);}}\
.badge{{display:inline-block;padding:4px 10px;border-radius:999px;font-size:12px;font-weight:600;color:#fff;background:{badge_bg};margin-bottom:14px;}}\
h1{{margin:0 0 10px;font-size:20px;line-height:1.3;}}\
.muted{{margin:0;font-size:14px;line-height:1.5;color:#a1a1aa;}}\
.detail{{margin:16px 0 0;padding:10px 12px;border-radius:8px;background:#1f1f23;font-size:13px;color:#e4e4e7;word-break:break-word;}}\
</style>\
</head>\
<body>\
<main class=\"card\">\
<div class=\"badge\">{badge_label}</div>\
<h1>{heading}</h1>\
<p class=\"muted\">{body}</p>\
{detail_block}\
</main>\
</body>\
</html>",
        title = html_escape(title),
        heading = html_escape(heading),
        body = html_escape(body_text),
    );
    let mut resp = (status, html).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CALLBACK_CSP),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    resp
}

pub(crate) async fn callback(
    State(s): State<AppState>,
    Query(query): Query<OAuthCallbackQuery>,
) -> Response {
    handle_oauth_callback(s, query, None).await
}

async fn handle_oauth_callback(
    s: AppState,
    query: OAuthCallbackQuery,
    expected_flow_id: Option<&str>,
) -> Response {
    let Some(state_param) = query
        .state
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return callback_html_response(
            StatusCode::BAD_REQUEST,
            false,
            "Factory Sign-In Failed",
            "Invalid OAuth Callback",
            "Return to Factory and start sign-in again.",
            Some("Missing OAuth state parameter."),
        );
    };

    let now = now_epoch();
    let flow = match s
        .auth_flows
        .begin_callback_by_state(state_param, expected_flow_id, now)
    {
        Ok(flow) => flow,
        Err(CallbackLookupError::NotFound) => {
            return callback_html_response(
                StatusCode::BAD_REQUEST,
                false,
                "Factory Sign-In Failed",
                "Unknown OAuth Session",
                "Return to Factory and start sign-in again.",
                Some("This sign-in state is invalid or has expired."),
            );
        }
        Err(CallbackLookupError::Expired) => {
            return callback_html_response(
                StatusCode::BAD_REQUEST,
                false,
                "Factory Sign-In Expired",
                "Sign-In Session Expired",
                "Return to Factory and start sign-in again.",
                Some("This OAuth session expired before sign-in completed."),
            );
        }
        Err(CallbackLookupError::AlreadyProcessed) => {
            return callback_html_response(
                StatusCode::BAD_REQUEST,
                false,
                "Factory Sign-In",
                "Session Already Processed",
                "You can close this tab and return to Factory.",
                None,
            );
        }
    };

    if let Some(oauth_err) = query
        .error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        let raw = match query
            .error_description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            Some(desc) => format!("{oauth_err}: {desc}"),
            None => oauth_err.to_owned(),
        };
        let sanitized = sanitize_oauth_error(&raw, &[]);
        s.auth_flows
            .mark_failed(&flow.flow_id, sanitized.clone(), false, now_epoch());
        return callback_html_response(
            StatusCode::BAD_REQUEST,
            false,
            "Factory Sign-In Failed",
            "Authorization Declined",
            "Return to Factory to try signing in again.",
            Some(&sanitized),
        );
    }

    let Some(code) = query
        .code
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    else {
        let msg = "Missing authorization code in OAuth callback".to_owned();
        s.auth_flows
            .mark_failed(&flow.flow_id, msg.clone(), false, now_epoch());
        return callback_html_response(
            StatusCode::BAD_REQUEST,
            false,
            "Factory Sign-In Failed",
            "Missing Authorization Code",
            "Return to Factory and try signing in again.",
            Some(&msg),
        );
    };

    let Some(cfg) = s.oauth_configs.get(flow.snapshot.provider) else {
        let msg = "OAuth provider configuration is missing".to_owned();
        s.auth_flows
            .mark_failed(&flow.flow_id, msg.clone(), false, now_epoch());
        return callback_html_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            false,
            "Factory Sign-In Failed",
            "Configuration Error",
            "Return to Factory and check Coordinator OAuth settings.",
            Some(&msg),
        );
    };

    let (Some(code_verifier), Some(redirect_uri)) =
        (flow.code_verifier.as_deref(), flow.redirect_uri.as_deref())
    else {
        let msg = "OAuth PKCE session parameters are missing".to_owned();
        s.auth_flows
            .mark_failed(&flow.flow_id, msg.clone(), false, now_epoch());
        return callback_html_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            false,
            "Factory Sign-In Failed",
            "Session Error",
            "Return to Factory and start sign-in again.",
            Some(&msg),
        );
    };

    let dynamic_client_id = if flow.dynamic_agent_client {
        match query
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|cid| cid.starts_with("oaiapp_") && !cid.chars().any(char::is_control))
        {
            Some(cid) => Some(cid.to_owned()),
            None => {
                let msg = "Missing dynamic client_id in ChatGPT OAuth callback".to_owned();
                s.auth_flows
                    .mark_failed(&flow.flow_id, msg.clone(), false, now_epoch());
                return callback_html_response(
                    StatusCode::BAD_REQUEST,
                    false,
                    "Factory Sign-In Failed",
                    "Missing Client ID",
                    "Return to Factory and try signing in again.",
                    Some(&msg),
                );
            }
        }
    } else {
        None
    };

    let client = match s.relay_client() {
        Ok(c) => c,
        Err(api_err) => {
            s.auth_flows
                .mark_failed(&flow.flow_id, api_err.1.clone(), false, now_epoch());
            return callback_html_response(
                StatusCode::SERVICE_UNAVAILABLE,
                false,
                "Factory Sign-In Failed",
                "Coordinator Unavailable",
                "Return to Factory and try signing in again.",
                Some(&api_err.1),
            );
        }
    };

    let token_resp = match exchange_authorization_code(
        client,
        cfg,
        dynamic_client_id.as_deref(),
        flow.resource.as_deref(),
        code,
        redirect_uri,
        code_verifier,
        flow.state.as_deref(),
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => {
            let msg = err.message().to_owned();
            s.auth_flows
                .mark_failed(&flow.flow_id, msg.clone(), false, now_epoch());
            return callback_html_response(
                StatusCode::BAD_REQUEST,
                false,
                "Factory Sign-In Failed",
                "Token Exchange Failed",
                "Return to Factory and try signing in again.",
                Some(&msg),
            );
        }
    };

    let done_now = now_epoch();
    match persist_completed_oauth(&s, &flow, token_resp, done_now).await {
        Ok(summary) => {
            let detail = summary
                .display_identity
                .clone()
                .unwrap_or_else(|| summary.label.clone());
            s.auth_flows
                .mark_completed(&flow.flow_id, summary, done_now);
            callback_html_response(
                StatusCode::OK,
                true,
                "Connected to Factory",
                "Connected to Factory",
                "You can close this tab and return to Factory.",
                Some(&detail),
            )
        }
        Err(api_err) => {
            s.auth_flows
                .mark_failed(&flow.flow_id, api_err.1.clone(), false, done_now);
            callback_html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                false,
                "Factory Sign-In Failed",
                "Could Not Save Credentials",
                "Return to Factory and try signing in again.",
                Some(&api_err.1),
            )
        }
    }
}

// ---------------------------------------------------------------- worker-delegated CLI OAuth jobs

pub(crate) async fn worker_claim_auth_job(
    State(s): State<AppState>,
    Json(req): Json<WorkerAuthJobClaimRequest>,
) -> Result<Response, ApiError> {
    if !valid_worker_id(&req.worker_id) {
        return Err(ApiError::bad_request(
            "worker_id must be 1-128 chars of [A-Za-z0-9._:-]",
        ));
    }
    let now = now_epoch();
    match s
        .auth_flows
        .claim_worker_auth_job(&req.worker_id, &req.available_clis, now)
    {
        Some(job) => Ok(Json(job).into_response()),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

pub(crate) async fn worker_report_auth_url(
    State(s): State<AppState>,
    Path(flow_id): Path<String>,
    Json(req): Json<WorkerAuthJobUrlRequest>,
) -> Result<Json<Value>, ApiError> {
    if !valid_flow_id(&flow_id) {
        return Err(ApiError::bad_request("invalid OAuth flow_id"));
    }
    if !valid_worker_id(&req.worker_id) {
        return Err(ApiError::bad_request(
            "worker_id must be 1-128 chars of [A-Za-z0-9._:-]",
        ));
    }
    s.auth_flows.report_worker_auth_url(
        &flow_id,
        &req.worker_id,
        &req.auth_url,
        req.captured_client_id.as_deref(),
        &s.oauth_configs,
        now_epoch(),
    )?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct WorkerAuthCodeQuery {
    worker_id: String,
}

pub(crate) async fn worker_poll_auth_code(
    State(s): State<AppState>,
    Path(flow_id): Path<String>,
    Query(query): Query<WorkerAuthCodeQuery>,
) -> Result<Response, ApiError> {
    if !valid_flow_id(&flow_id) {
        return Err(ApiError::bad_request("invalid OAuth flow_id"));
    }
    if !valid_worker_id(&query.worker_id) {
        return Err(ApiError::bad_request(
            "worker_id must be 1-128 chars of [A-Za-z0-9._:-]",
        ));
    }
    match s
        .auth_flows
        .take_worker_auth_code(&flow_id, &query.worker_id, now_epoch())?
    {
        Some(code_or_url) => Ok(Json(WorkerAuthJobCodeResponse { code_or_url }).into_response()),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

fn clean_worker_token_field(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 16_384 && !s.chars().any(char::is_control))
        .map(str::to_owned)
}

pub(crate) async fn worker_report_auth_result(
    State(s): State<AppState>,
    Path(flow_id): Path<String>,
    Json(req): Json<WorkerAuthJobResultRequest>,
) -> Result<Json<Value>, ApiError> {
    if !valid_flow_id(&flow_id) {
        return Err(ApiError::bad_request("invalid OAuth flow_id"));
    }
    if !valid_worker_id(&req.worker_id) {
        return Err(ApiError::bad_request(
            "worker_id must be 1-128 chars of [A-Za-z0-9._:-]",
        ));
    }

    let now = now_epoch();
    let flow = s
        .auth_flows
        .begin_worker_auth_result(&flow_id, &req.worker_id, now)?;

    if !req.ok {
        let raw_err = req
            .error
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .unwrap_or("worker CLI sign-in failed");
        let sanitized = sanitize_oauth_error(raw_err, &[]);
        s.auth_flows
            .mark_failed(&flow_id, sanitized, false, now_epoch());
        return Ok(Json(json!({ "ok": true })));
    }

    let Some(access_token) = clean_worker_token_field(req.access_token.as_deref()) else {
        s.auth_flows.cancel_worker_auth_result(&flow_id);
        return Err(ApiError::bad_request(
            "worker auth result requires a valid non-empty access_token",
        ));
    };
    let refresh_token = clean_worker_token_field(req.refresh_token.as_deref());
    let id_token = clean_worker_token_field(req.id_token.as_deref());
    let expires_at = req
        .expires_at
        .filter(|&v| v > 0)
        .map(|v| if v > 10_000_000_000 { v / 1000 } else { v });

    let mut extra = BTreeMap::new();
    for (k, v) in req.extra.into_iter().take(MAX_WORKER_EXTRA_ENTRIES) {
        let key = k.trim();
        let val = v.trim();
        if !key.is_empty()
            && key.len() <= 64
            && !key.chars().any(char::is_control)
            && !val.is_empty()
            && val.len() <= 1024
            && !val.chars().any(char::is_control)
        {
            extra.insert(key.to_owned(), val.to_owned());
        }
    }
    if let Some(cid) = flow
        .captured_client_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        extra
            .entry("client_id".to_owned())
            .or_insert_with(|| cid.trim().to_owned());
    }

    let token_resp = TokenEndpointResponse {
        access_token,
        refresh_token,
        id_token,
        expires_in: None,
        expires_at,
        account_id: clean_identity_field(req.account_id.as_deref()),
        email: clean_identity_field(req.email.as_deref()),
        extra,
    };

    let done_now = now_epoch();
    match persist_completed_oauth(&s, &flow, token_resp, done_now).await {
        Ok(summary) => {
            s.auth_flows.mark_completed(&flow_id, summary, done_now);
            Ok(Json(json!({ "ok": true })))
        }
        Err(api_err) => {
            s.auth_flows
                .mark_failed(&flow_id, api_err.1.clone(), false, done_now);
            Err(api_err)
        }
    }
}

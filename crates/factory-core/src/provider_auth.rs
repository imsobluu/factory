//! Pure domain models for Coordinator-managed provider instances, auth flows,
//! and lease-scoped worker credential grants (adapted from T3 Code Nightly conventions).
use crate::{AccountKind, AgentCli};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Settings sign-ins run in a fresh home with no inherited provider credentials.
/// The coordinator and delegated workers use the same environment allowlist.
pub fn isolate_provider_login(command: &mut std::process::Command, home: &std::path::Path) {
    command.env_clear();
    for key in [
        "PATH",
        "LANG",
        "LC_ALL",
        "SystemRoot",
        "WINDIR",
        "PATHEXT",
        "COMSPEC",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "XDG_CONFIG_HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "TMPDIR",
        "TMP",
        "TEMP",
    ] {
        command.env(key, home);
    }
}

/// Configure only the trusted Settings login command, never a builder or reviewer.
pub fn configure_provider_login(
    command: &mut std::process::Command,
    provider: AgentCli,
    dir: &std::path::Path,
) {
    isolate_provider_login(command, dir);
    if provider == AgentCli::Claude {
        command.env("CLAUDE_CONFIG_DIR", dir).env("BROWSER", "true");
        // Security.framework resolves the default Keychain via HOME. Claude
        // scopes both its files and Keychain service name to CLAUDE_CONFIG_DIR.
        #[cfg(target_os = "macos")]
        if let Some(home) = std::env::home_dir().filter(|p| p.is_absolute()) {
            command.env("HOME", home);
        }
    }
}

pub const CLAUDE_KEYCHAIN_ERROR: &str = "Claude sign-in could not access credentials in macOS Keychain. Check that the login keychain is unlocked and retry sign-in.";

/// Live operational health of a Coordinator-managed provider instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderInstanceStatus {
    Connected,
    Cooldown,
    Expired,
    Error,
    Disabled,
}

/// Safe public summary of a connected provider instance (never contains secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInstanceSummary {
    pub id: String,
    pub provider: AgentCli,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    pub auth_kind: AccountKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_identity: Option<String>,
    pub priority: i32,
    pub enabled: bool,
    pub status: ProviderInstanceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_remaining_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refreshed_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Persisted metadata row for a provider instance (stored in SQLite with zero secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInstanceRecord {
    pub id: String,
    pub provider: AgentCli,
    pub label: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub accent_color: Option<String>,
    pub auth_kind: AccountKind,
    #[serde(default)]
    pub account_fingerprint: Option<String>,
    #[serde(default)]
    pub display_identity: Option<String>,
    pub priority: i32,
    pub enabled: bool,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub cooldown_until: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_refreshed_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl ProviderInstanceRecord {
    /// Compute the public summary with live status derived against `now_epoch_sec`.
    pub fn summary(&self, now_epoch_sec: i64) -> ProviderInstanceSummary {
        let cooldown_remaining = self
            .cooldown_until
            .filter(|&until| until > now_epoch_sec)
            .map(|until| (until - now_epoch_sec) as u64);
        let status = if !self.enabled {
            ProviderInstanceStatus::Disabled
        } else if cooldown_remaining.is_some() {
            ProviderInstanceStatus::Cooldown
        } else if self
            .expires_at
            .is_some_and(|exp| exp <= now_epoch_sec && self.auth_kind == AccountKind::OAuth)
        {
            ProviderInstanceStatus::Expired
        } else if self
            .last_error
            .as_deref()
            .is_some_and(|e| !e.trim().is_empty())
        {
            ProviderInstanceStatus::Error
        } else {
            ProviderInstanceStatus::Connected
        };
        ProviderInstanceSummary {
            id: self.id.clone(),
            provider: self.provider,
            label: self.label.clone(),
            display_name: self.display_name.clone(),
            accent_color: self.accent_color.clone(),
            auth_kind: self.auth_kind,
            account_fingerprint: self.account_fingerprint.clone(),
            display_identity: self.display_identity.clone(),
            priority: self.priority,
            enabled: self.enabled,
            status,
            expires_at: self.expires_at,
            cooldown_until: self.cooldown_until,
            cooldown_remaining_sec: cooldown_remaining,
            last_error: self.last_error.clone(),
            last_refreshed_at: self.last_refreshed_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// A missing field preserves the current value. Empty display names and colors
/// clear their overrides without changing the connection's original label.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderInstancePatch {
    pub label: Option<String>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
    pub display_name: Option<String>,
    pub accent_color: Option<String>,
}

/// Secret payload persisted exclusively in `ServerSecretStore` (`state/secrets/<sha256>.bin`),
/// never in SQLite, logs, or `factory.toml`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderSecretPayload {
    ApiKey {
        api_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_url: Option<String>,
    },
    OAuth {
        access_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<i64>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        extra: BTreeMap<String, String>,
    },
}

impl std::fmt::Debug for ProviderSecretPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApiKey { base_url, .. } => f
                .debug_struct("ApiKey")
                .field("api_key", &"[REDACTED]")
                .field("base_url", base_url)
                .finish(),
            Self::OAuth {
                account_id,
                expires_at,
                ..
            } => f
                .debug_struct("OAuth")
                .field("access_token", &"[REDACTED]")
                .field("refresh_token", &"[REDACTED]")
                .field("account_id", account_id)
                .field("expires_at", expires_at)
                .finish(),
        }
    }
}

/// Lease-scoped credential grant issued by the Coordinator to a worker holding an active lease.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LeaseCredentialGrant {
    /// API-key account stays on the Coordinator; worker proxies upstream through the Coordinator
    /// relay endpoint using a short-lived lease token (`fpl_<uuid>`).
    CoordinatorProxy {
        instance_id: String,
        provider: AgentCli,
        /// Relative or absolute upstream relay path on the Coordinator (e.g. `/api/v1/worker/proxy/openai/v1`).
        relay_path: String,
        lease_token: String,
        expires_at: i64,
    },
    /// Managed OAuth access token (never includes long-lived refresh token) scoped to the turn.
    ManagedAccessToken {
        instance_id: String,
        provider: AgentCli,
        access_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_mode: Option<String>,
        expires_at: i64,
    },
}

impl std::fmt::Debug for LeaseCredentialGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CoordinatorProxy {
                instance_id,
                provider,
                relay_path,
                expires_at,
                ..
            } => f
                .debug_struct("CoordinatorProxy")
                .field("instance_id", instance_id)
                .field("provider", provider)
                .field("relay_path", relay_path)
                .field("lease_token", &"[REDACTED]")
                .field("expires_at", expires_at)
                .finish(),
            Self::ManagedAccessToken {
                instance_id,
                provider,
                id_token,
                account_id,
                email,
                token_mode,
                expires_at,
                ..
            } => f
                .debug_struct("ManagedAccessToken")
                .field("instance_id", instance_id)
                .field("provider", provider)
                .field("access_token", &"[REDACTED]")
                .field("id_token", &id_token.as_ref().map(|_| "[REDACTED]"))
                .field("account_id", account_id)
                .field("email", email)
                .field("token_mode", token_mode)
                .field("expires_at", expires_at)
                .finish(),
        }
    }
}

/// Worker request to obtain lease-scoped credentials from the Coordinator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseCredentialRequest {
    pub worker_id: String,
    pub provider: AgentCli,
    #[serde(default)]
    pub tried_instance_ids: Vec<String>,
}

/// Worker report that a Coordinator-managed instance hit quota/rate limits during a turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseQuotaHitRequest {
    pub worker_id: String,
    pub instance_id: String,
    #[serde(default)]
    pub cooldown_sec: Option<u64>,
    #[serde(default)]
    pub resets_at: Option<i64>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Worker request to defer an active leased run until a provider's quota resets
/// (`UsageLimitRecovery` auto-resume, adapted from T3 Code Nightly).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseQuotaDeferRequest {
    pub worker_id: String,
    pub lease_token: uuid::Uuid,
    pub retry_after: i64,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Single model advertised by a provider's live CLI/RPC catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

impl ProviderModelInfo {
    pub fn is_valid(&self) -> bool {
        let id = self.id.trim();
        !id.is_empty()
            && id.len() <= 128
            && !id.chars().any(char::is_control)
            && self.display_name.as_deref().is_none_or(|d| {
                !d.trim().is_empty() && d.len() <= 128 && !d.chars().any(char::is_control)
            })
            && self.supported_efforts.len() <= 16
            && self.supported_efforts.iter().all(|e| {
                let t = e.trim();
                !t.is_empty() && t.len() <= 32 && !t.chars().any(char::is_control)
            })
            && self.default_effort.as_deref().is_none_or(|e| {
                let t = e.trim();
                !t.is_empty() && t.len() <= 32 && !t.chars().any(char::is_control)
            })
    }
}

/// Live model & reasoning-effort catalog reported by workers for a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModelCatalog {
    pub provider: AgentCli,
    pub models: Vec<ProviderModelInfo>,
    pub updated_at: i64,
}

impl ProviderModelCatalog {
    pub fn is_valid(&self) -> bool {
        self.updated_at >= 0
            && self.models.len() <= 128
            && self.models.iter().all(ProviderModelInfo::is_valid)
    }
}

/// Coordinator `GET /api/v1/providers/models` response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModelsResponse {
    pub providers: Vec<ProviderModelCatalog>,
}

/// Worker request to claim a pending CLI-backed OAuth login job (e.g. `claude auth login` or
/// `agy acp --login`) when the Coordinator runs in a minimal container without provider CLIs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerAuthJobClaimRequest {
    pub worker_id: String,
    #[serde(default)]
    pub available_clis: Vec<AgentCli>,
}

/// Coordinator assignment of a CLI-backed OAuth login job to a connected worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerAuthJobClaimResponse {
    pub flow_id: String,
    pub provider: AgentCli,
}

/// Worker report of the live OAuth authorization URL printed by the provider CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerAuthJobUrlRequest {
    pub worker_id: String,
    pub auth_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_client_id: Option<String>,
}

/// Coordinator delivery of the user-pasted code/URL to the assigned worker's running CLI login.
#[derive(Clone, Serialize, Deserialize)]
pub struct WorkerAuthJobCodeResponse {
    pub code_or_url: String,
}

impl std::fmt::Debug for WorkerAuthJobCodeResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerAuthJobCodeResponse")
            .field("code_or_url", &"[REDACTED]")
            .finish()
    }
}

/// Worker completion report for a delegated CLI OAuth login job (redacted Debug; worker deletes
/// its ephemeral tempdir immediately after posting).
#[derive(Clone, Serialize, Deserialize)]
pub struct WorkerAuthJobResultRequest {
    pub worker_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl std::fmt::Debug for WorkerAuthJobResultRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerAuthJobResultRequest")
            .field("worker_id", &self.worker_id)
            .field("ok", &self.ok)
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("id_token", &self.id_token.as_ref().map(|_| "[REDACTED]"))
            .field("expires_at", &self.expires_at)
            .field("account_id", &self.account_id)
            .field("email", &self.email)
            .field("error", &self.error)
            .finish()
    }
}

/// Supported interactive subscription OAuth flows initiated from the Factory UI
/// and hosted by the Coordinator (adapted from T3 Code Nightly conventions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuthMethod {
    /// Browser OAuth 2.0 + PKCE (S256) with Coordinator callback URL (+ code/URL paste fallback).
    #[serde(rename = "oauth_pkce")]
    OAuthPkce,
    /// Headless OAuth 2.0 Device Authorization Grant (`verification_uri` + `user_code` polling).
    #[serde(rename = "oauth_device_code")]
    OAuthDeviceCode,
    /// Browser OAuth 2.0 + PKCE where user pastes the one-time authorization code or redirect URL.
    #[serde(rename = "oauth_code_paste")]
    OAuthCodePaste,
}

/// Lifecycle state of an in-flight Coordinator OAuth authorization flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuthFlowStatus {
    PendingBrowser,
    PendingDeviceCode,
    PendingCodePaste,
    Completed,
    Failed,
    Expired,
}

/// UI request to begin a Coordinator-hosted OAuth flow for a provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartProviderAuthRequest {
    pub provider: AgentCli,
    #[serde(default)]
    pub method: Option<ProviderAuthMethod>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub priority: Option<i32>,
    /// Optional existing provider instance ID to re-authorize in place.
    #[serde(default)]
    pub reconnect_instance_id: Option<String>,
    /// Optional explicit public base URL override for the Coordinator callback URL.
    #[serde(default)]
    pub callback_base_url: Option<String>,
}

/// UI request to finish an OAuth flow via pasted authorization code, `code#state`,
/// or full callback redirect URL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteProviderAuthRequest {
    pub code_or_url: String,
}

/// Public snapshot of an OAuth authorization flow (never contains PKCE verifier or tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAuthFlowSnapshot {
    pub flow_id: String,
    pub provider: AgentCli,
    pub method: ProviderAuthMethod,
    pub status: ProviderAuthFlowStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<ProviderInstanceSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Validate a provider instance ID (`1..=64` ASCII `[A-Za-z0-9._-]`).
pub fn valid_provider_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// RFC 4648 URL-safe Base64 encoding without padding (`=`).
pub fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[(n & 0x3f) as usize] as char);
    }
    match remainder {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        }
        _ => {}
    }
    out
}

/// RFC 4648 Base64/Base64URL decoder accepting optional `=` padding.
pub fn base64url_decode(input: &str) -> Result<Vec<u8>, &'static str> {
    let trimmed = input.trim().trim_end_matches('=');
    if trimmed.len() % 4 == 1 {
        return Err("invalid base64url length");
    }
    let mut vals = Vec::with_capacity(trimmed.len());
    for byte in trimmed.bytes() {
        let v = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return Err("invalid base64url character"),
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let (chunks, remainder) = vals.as_chunks::<4>();
    for c in chunks {
        let n =
            ((c[0] as u32) << 18) | ((c[1] as u32) << 12) | ((c[2] as u32) << 6) | (c[3] as u32);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }
    match remainder {
        [a, b] => {
            let n = ((*a as u32) << 18) | ((*b as u32) << 12);
            out.push(((n >> 16) & 0xff) as u8);
        }
        [a, b, c] => {
            let n = ((*a as u32) << 18) | ((*b as u32) << 12) | ((*c as u32) << 6);
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
        }
        _ => {}
    }
    Ok(out)
}

/// Compute RFC 7636 PKCE `S256` code challenge: `BASE64URL(SHA256(ASCII(verifier)))`.
pub fn pkce_code_challenge_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_encode(&digest)
}

/// Decode the JSON payload section of a JWT without verifying the signature.
/// Used strictly for extracting display identity (`email`, `sub`, `account_id`)
/// from tokens received directly over TLS from the provider's token endpoint.
pub fn decode_jwt_claims_unverified(jwt: &str) -> Option<serde_json::Value> {
    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let decoded = base64url_decode(payload).ok()?;
    serde_json::from_slice(&decoded).ok()
}

/// Extract `(authorization_code, optional_state)` from user-pasted callback input:
/// - Full redirect URL (`https://.../callback?code=...&state=...`)
/// - Query fragment (`code=...&state=...`)
/// - Claude-style `<code>#<state>` string
/// - Raw authorization code (`<code>`)
pub fn parse_oauth_callback_input(input: &str) -> Result<(String, Option<String>), &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("authorization code or callback URL is required");
    }
    if trimmed.contains("://") {
        let parsed = url::Url::parse(trimmed).map_err(|_| "invalid callback URL")?;
        let mut code = None;
        let mut state = None;
        for (k, v) in parsed.query_pairs() {
            if k == "code" && !v.trim().is_empty() {
                code = Some(v.trim().to_owned());
            } else if k == "state" && !v.trim().is_empty() {
                state = Some(v.trim().to_owned());
            } else if k == "error" && !v.trim().is_empty() {
                return Err("provider callback returned an OAuth error");
            }
        }
        let code = code.ok_or("callback URL does not contain a code parameter")?;
        return Ok((code, state));
    }
    if trimmed.contains("code=") {
        let synthetic = format!(
            "https://callback.invalid/?{}",
            trimmed.trim_start_matches('?')
        );
        if let Ok(parsed) = url::Url::parse(&synthetic) {
            let mut code = None;
            let mut state = None;
            for (k, v) in parsed.query_pairs() {
                if k == "code" && !v.trim().is_empty() {
                    code = Some(v.trim().to_owned());
                } else if k == "state" && !v.trim().is_empty() {
                    state = Some(v.trim().to_owned());
                }
            }
            if let Some(code) = code {
                return Ok((code, state));
            }
        }
    }
    if let Some((code_part, state_part)) = trimmed.split_once('#') {
        let code = code_part.trim();
        let state = state_part.trim();
        if code.is_empty() {
            return Err("authorization code is empty");
        }
        return Ok((
            code.to_owned(),
            (!state.is_empty()).then(|| state.to_owned()),
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("authorization code must not contain whitespace");
    }
    Ok((trimmed.to_owned(), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_login_keeps_configuration_and_secrets_isolated() {
        let dir = tempfile::tempdir().unwrap();
        for provider in [AgentCli::Claude, AgentCli::Antigravity, AgentCli::Codex] {
            let mut cmd = std::process::Command::new("fixture");
            cmd.env("ANTHROPIC_API_KEY", "fixture")
                .env("FACTORY_SERVER_TOKEN", "fixture");
            configure_provider_login(&mut cmd, provider, dir.path());
            let vars: BTreeMap<_, _> = cmd
                .get_envs()
                .filter_map(|(k, v)| v.map(|v| (k.to_str().unwrap(), v)))
                .collect();
            assert!(!vars.contains_key("ANTHROPIC_API_KEY"));
            assert!(!vars.contains_key("FACTORY_SERVER_TOKEN"));
            for key in ["XDG_CONFIG_HOME", "TMPDIR", "USERPROFILE", "APPDATA"] {
                assert_eq!(vars[key], dir.path());
            }
            if provider == AgentCli::Claude {
                assert_eq!(vars["CLAUDE_CONFIG_DIR"], dir.path());
            } else {
                assert!(!vars.contains_key("CLAUDE_CONFIG_DIR"));
            }
            if cfg!(target_os = "macos") && provider == AgentCli::Claude {
                assert_eq!(vars["HOME"], std::env::home_dir().unwrap());
            } else {
                assert_eq!(vars["HOME"], dir.path());
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn claude_login_resolves_the_same_default_keychain_as_the_host() {
        let query = || {
            let mut cmd = std::process::Command::new("/usr/bin/security");
            cmd.args(["default-keychain", "-d", "user"]);
            cmd
        };
        let host = query().output().unwrap();
        if !host.status.success() {
            return; // Headless machines may not have a login keychain.
        }
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = query();
        configure_provider_login(&mut cmd, AgentCli::Claude, dir.path());
        let isolated = cmd.output().unwrap();
        assert!(isolated.status.success());
        assert!(isolated.stdout == host.stdout);
    }

    #[test]
    fn pkce_s256_matches_rfc7636_test_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_code_challenge_s256(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn base64url_roundtrips_all_lengths() {
        for bytes in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0x00, 0xfb, 0xff, 0x3e, 0x3f],
        ] {
            let enc = base64url_encode(bytes);
            assert!(!enc.contains('='));
            assert!(!enc.contains('+'));
            assert!(!enc.contains('/'));
            let dec = base64url_decode(&enc).expect("decode");
            assert_eq!(dec, bytes);
        }
        assert!(base64url_decode("a").is_err());
        assert!(base64url_decode("ab$d").is_err());
    }

    #[test]
    fn decode_jwt_claims_extracts_payload() {
        let header = base64url_encode(br#"{"alg":"RS256"}"#);
        let payload = base64url_encode(br#"{"email":"dev@example.com","sub":"user_123"}"#);
        let jwt = format!("{header}.{payload}.sig");
        let claims = decode_jwt_claims_unverified(&jwt).expect("claims");
        assert_eq!(claims["email"], "dev@example.com");
        assert_eq!(claims["sub"], "user_123");
        assert!(decode_jwt_claims_unverified("not-a-jwt").is_none());
    }

    #[test]
    fn parse_oauth_callback_input_handles_url_hash_and_raw_code() {
        assert_eq!(
            parse_oauth_callback_input(
                "https://coord.example.com/api/v1/providers/auth/callback?code=abc123&state=st99"
            )
            .expect("url"),
            ("abc123".into(), Some("st99".into()))
        );
        assert_eq!(
            parse_oauth_callback_input("code_xyz#state_42").expect("hash"),
            ("code_xyz".into(), Some("state_42".into()))
        );
        assert_eq!(
            parse_oauth_callback_input("raw_code_only").expect("raw"),
            ("raw_code_only".into(), None)
        );
        assert!(
            parse_oauth_callback_input("https://coord.example.com/callback?error=access_denied")
                .is_err()
        );
        assert!(parse_oauth_callback_input("   ").is_err());
    }

    #[test]
    fn provider_model_catalog_validates_bounds_and_control_chars() {
        let valid = ProviderModelCatalog {
            provider: AgentCli::Codex,
            models: vec![ProviderModelInfo {
                id: "gpt-5.4".into(),
                display_name: Some("GPT-5.4".into()),
                is_default: true,
                supported_efforts: vec!["low".into(), "medium".into(), "high".into()],
                default_effort: Some("medium".into()),
            }],
            updated_at: 1_700_000_000,
        };
        assert!(valid.is_valid());

        let mut bad_ctrl = valid.clone();
        bad_ctrl.models[0].id = "gpt-5\n4".into();
        assert!(!bad_ctrl.is_valid());

        let mut bad_empty = valid;
        bad_empty.models[0].supported_efforts.push("   ".into());
        assert!(!bad_empty.is_valid());
    }

    #[test]
    fn provider_instance_summary_derives_status_precedence() {
        let base = ProviderInstanceRecord {
            id: "codex-main".into(),
            provider: AgentCli::Codex,
            label: "Codex Main".into(),
            display_name: None,
            accent_color: None,
            auth_kind: AccountKind::OAuth,
            account_fingerprint: Some("acct_1234".into()),
            display_identity: Some("dev@example.com".into()),
            priority: 10,
            enabled: true,
            expires_at: Some(2000),
            cooldown_until: None,
            last_error: None,
            last_refreshed_at: Some(1000),
            created_at: 900,
            updated_at: 1000,
        };
        assert_eq!(base.summary(1500).status, ProviderInstanceStatus::Connected);
        assert_eq!(base.summary(2000).status, ProviderInstanceStatus::Expired);

        let mut cooling = base.clone();
        cooling.cooldown_until = Some(1800);
        let s = cooling.summary(1500);
        assert_eq!(s.status, ProviderInstanceStatus::Cooldown);
        assert_eq!(s.cooldown_remaining_sec, Some(300));

        let mut disabled = cooling.clone();
        disabled.enabled = false;
        assert_eq!(
            disabled.summary(1500).status,
            ProviderInstanceStatus::Disabled
        );

        let mut errored = base;
        errored.last_error = Some("401 unauthorized".into());
        assert_eq!(errored.summary(1500).status, ProviderInstanceStatus::Error);
    }

    #[test]
    fn secret_payload_debug_redacts_secrets() {
        let payload = ProviderSecretPayload::ApiKey {
            api_key: "sk-super-secret-value".into(),
            base_url: None,
        };
        let rendered = format!("{payload:?}");
        assert!(!rendered.contains("sk-super-secret-value"));
        assert!(rendered.contains("REDACTED"));
    }
}

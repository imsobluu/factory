//! Pure domain models for Coordinator-managed provider instances, auth flows,
//! and lease-scoped worker credential grants (adapted from T3 Code Nightly conventions).
use crate::{AccountKind, AgentCli};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
        account_id: Option<String>,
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
                account_id,
                expires_at,
                ..
            } => f
                .debug_struct("ManagedAccessToken")
                .field("instance_id", instance_id)
                .field("provider", provider)
                .field("access_token", &"[REDACTED]")
                .field("account_id", account_id)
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
    pub reason: Option<String>,
}

/// Validate a provider instance ID (`1..=64` ASCII `[A-Za-z0-9._-]`).
pub fn valid_provider_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_instance_summary_derives_status_precedence() {
        let base = ProviderInstanceRecord {
            id: "codex-main".into(),
            provider: AgentCli::Codex,
            label: "Codex Main".into(),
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

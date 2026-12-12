//! Coordinator-managed provider instance CRUD, lease-scoped credential broker,
//! and upstream inference relay endpoints.
use crate::{
    ApiError, AppState,
    oauth::{ensure_fresh_oauth_token, managed_oauth_token_mode_and_id_token, refresh_window_sec},
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use factory_core::{
    AccountKind, AgentCli, Lease, LeaseCredentialGrant, LeaseCredentialRequest,
    LeaseQuotaDeferRequest, LeaseQuotaHitRequest, ProviderInstancePatch, ProviderInstanceRecord,
    ProviderModelCatalog, ProviderModelInfo, ProviderModelsResponse, ProviderSecretPayload,
    StateStore, Uuid, sha256, valid_provider_instance_id, valid_worker_id,
};
use factory_proxy::{
    RelayTarget, constant_time_eq, relay_provider_request, validate_provider_api_key,
    validate_upstream_url,
};
use factory_store::StoreError;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const LEASE_TOKEN_TTL_SEC: i64 = 900;
pub(crate) const MAX_RELAY_REQUEST_BYTES: usize = 64 * 1024 * 1024;
const MAX_LABEL_CHARS: usize = 128;
const MAX_REASON_CHARS: usize = 512;
const DEFAULT_COOLDOWN_SEC: u64 = 300;
const MAX_COOLDOWN_SEC: u64 = 86_400;
const MODEL_CATALOG_STALE_SEC: i64 = 3600;
pub(crate) const RATE_SAMPLE_TTL_SEC: i64 = 600;
pub(crate) const DEFAULT_PROVIDER_PRIORITY: i32 = 100;

/// Short-lived lease-scoped relay token (`fpl_<uuid>`) held in Coordinator memory.
#[derive(Debug, Clone)]
pub(crate) struct ActiveLeaseToken {
    pub(crate) run_id: String,
    pub(crate) worker_id: String,
    pub(crate) instance_id: String,
    pub(crate) provider: AgentCli,
    pub(crate) expires_at: i64,
}

#[derive(Debug, Default)]
pub(crate) struct LeaseTokenStore {
    tokens: Mutex<BTreeMap<String, ActiveLeaseToken>>,
}

impl LeaseTokenStore {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, ActiveLeaseToken>> {
        match self.tokens.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub(crate) fn issue(
        &self,
        run_id: String,
        worker_id: String,
        instance_id: String,
        provider: AgentCli,
        now_epoch: i64,
    ) -> (String, i64) {
        let mut tokens = self.lock();
        tokens.retain(|_, tok| tok.expires_at > now_epoch);
        let token = format!("fpl_{}", Uuid::new_v4());
        let expires_at = now_epoch.saturating_add(LEASE_TOKEN_TTL_SEC);
        tokens.insert(
            token.clone(),
            ActiveLeaseToken {
                run_id,
                worker_id,
                instance_id,
                provider,
                expires_at,
            },
        );
        (token, expires_at)
    }

    pub(crate) fn lookup(&self, candidate: &str, now_epoch: i64) -> Option<ActiveLeaseToken> {
        let mut tokens = self.lock();
        tokens.retain(|_, tok| tok.expires_at > now_epoch);
        tokens.iter().find_map(|(stored, active)| {
            constant_time_eq(stored.as_bytes(), candidate.as_bytes()).then(|| active.clone())
        })
    }

    pub(crate) fn revoke_instance(&self, instance_id: &str) {
        let mut tokens = self.lock();
        tokens.retain(|_, tok| tok.instance_id != instance_id);
    }
}

pub(crate) fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub(crate) fn provider_slug(provider: AgentCli) -> &'static str {
    match provider {
        AgentCli::Codex => "codex",
        AgentCli::Claude => "claude",
        AgentCli::Antigravity => "antigravity",
    }
}

fn provider_segment(provider: AgentCli) -> &'static str {
    match provider {
        AgentCli::Codex => "openai",
        AgentCli::Claude => "anthropic",
        AgentCli::Antigravity => "gemini",
    }
}

fn parse_provider_segment(segment: &str) -> Option<AgentCli> {
    match segment {
        "openai" => Some(AgentCli::Codex),
        "anthropic" => Some(AgentCli::Claude),
        "gemini" => Some(AgentCli::Antigravity),
        _ => None,
    }
}

pub(crate) fn validate_label(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_LABEL_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err(ApiError::bad_request(
            "label must be 1-128 non-control characters",
        ));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn validate_instance_id(id: &str) -> Result<(), ApiError> {
    valid_provider_instance_id(id)
        .then_some(())
        .ok_or_else(|| ApiError::bad_request("invalid provider instance id"))
}

fn mask_api_key(api_key: &str) -> String {
    let chars: Vec<char> = api_key.chars().collect();
    if chars.len() <= 8 {
        return "***".to_owned();
    }
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    if api_key.starts_with("sk-ant-") && chars.len() >= 14 {
        format!("sk-ant-...{suffix}")
    } else if api_key.starts_with("sk-") && chars.len() >= 10 {
        format!("sk-...{suffix}")
    } else if chars.len() >= 12 {
        let prefix: String = chars[..3].iter().collect();
        format!("{prefix}...{suffix}")
    } else {
        format!("...{suffix}")
    }
}

pub(crate) fn fingerprint_secret(secret: &str) -> String {
    let digest = sha256(secret.as_bytes());
    let short = digest.get(..12).unwrap_or(&digest);
    format!("acct_{short}")
}

pub(crate) fn sanitize_reason(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clipped: String = trimmed.chars().take(MAX_REASON_CHARS).collect();
    Some(clipped)
}

// ---------------------------------------------------------------- UI provider CRUD

pub(crate) async fn list(State(s): State<AppState>) -> Result<Json<Value>, ApiError> {
    let records = s.db(|st| st.list_provider_instances()).await?;
    let now = now_epoch();
    let providers: Vec<_> = records.iter().map(|rec| rec.summary(now)).collect();
    Ok(Json(json!({ "providers": providers })))
}

fn merge_configured_model(
    by_provider: &mut BTreeMap<AgentCli, ProviderModelCatalog>,
    provider: AgentCli,
    raw_model: &str,
) {
    let id = raw_model.trim();
    if id.is_empty() {
        return;
    }
    let catalog = by_provider
        .entry(provider)
        .or_insert_with(|| ProviderModelCatalog {
            provider,
            models: Vec::new(),
            updated_at: 0,
        });
    if catalog.models.iter().any(|model| model.id == id) {
        return;
    }
    catalog.models.push(ProviderModelInfo {
        id: id.to_owned(),
        display_name: None,
        is_default: false,
        supported_efforts: Vec::new(),
        default_effort: None,
    });
}

pub(crate) async fn list_provider_models(
    State(s): State<AppState>,
) -> Result<Json<ProviderModelsResponse>, ApiError> {
    let live = s
        .db(|st| st.aggregated_provider_models(MODEL_CATALOG_STALE_SEC))
        .await?;
    let mut by_provider: BTreeMap<AgentCli, ProviderModelCatalog> = live
        .into_iter()
        .map(|catalog| (catalog.provider, catalog))
        .collect();
    let config = s.config();
    for (&provider, defaults) in &config.builder.defaults {
        if let Some(model) = defaults.model.as_deref() {
            merge_configured_model(&mut by_provider, provider, model);
        }
    }
    for route in &config.builder.routes {
        if let Some(model) = route.model.as_deref() {
            let provider = route.cli.unwrap_or(config.factory.default_builder);
            merge_configured_model(&mut by_provider, provider, model);
        }
    }
    let providers = by_provider.into_values().collect();
    Ok(Json(ProviderModelsResponse { providers }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateProviderRequest {
    provider: AgentCli,
    label: String,
    api_key: String,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default)]
    validate: Option<bool>,
}

pub(crate) async fn create(
    State(s): State<AppState>,
    Json(req): Json<CreateProviderRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let label = validate_label(&req.label)?;
    let api_key = req.api_key.trim();
    if api_key.is_empty() || api_key.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "api_key must be non-empty without control characters",
        ));
    }
    let base_url = match req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        Some(raw) => {
            Some(validate_upstream_url(raw).map_err(|e| ApiError::bad_request(e.to_string()))?)
        }
        None => None,
    };

    let should_validate = req.validate.unwrap_or(true);
    if should_validate {
        let client = s.relay_client()?;
        validate_provider_api_key(client, req.provider, api_key, base_url.as_deref())
            .await
            .map_err(|msg| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))?;
    }

    let uuid_simple = Uuid::new_v4().simple().to_string();
    let short_id = uuid_simple.get(..12).unwrap_or(&uuid_simple);
    let id = format!("{}_{short_id}", provider_slug(req.provider));
    let now = now_epoch();

    let payload = ProviderSecretPayload::ApiKey {
        api_key: api_key.to_owned(),
        base_url,
    };
    let secrets = s.secrets.clone();
    let provider = req.provider;
    let secret_id = id.clone();
    tokio::task::spawn_blocking(move || secrets.put(provider, &secret_id, &payload))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "secret store write task failed");
            ApiError::internal()
        })?
        .map_err(|e| {
            tracing::error!(error = %e, instance_id = %id, "failed to persist provider secret");
            ApiError::internal()
        })?;

    let rec = ProviderInstanceRecord {
        id: id.clone(),
        provider: req.provider,
        label,
        display_name: None,
        accent_color: None,
        auth_kind: AccountKind::ApiKey,
        account_fingerprint: Some(fingerprint_secret(api_key)),
        display_identity: Some(mask_api_key(api_key)),
        priority: req.priority.unwrap_or(DEFAULT_PROVIDER_PRIORITY),
        enabled: true,
        expires_at: None,
        cooldown_until: None,
        last_error: None,
        last_refreshed_at: should_validate.then_some(now),
        created_at: now,
        updated_at: now,
    };

    let db_rec = rec.clone();
    if let Err(err) = s.db(move |st| st.upsert_provider_instance(&db_rec)).await {
        let secrets = s.secrets.clone();
        let cleanup_id = id.clone();
        let _ = tokio::task::spawn_blocking(move || secrets.delete(provider, &cleanup_id)).await;
        return Err(err);
    }

    let summary = rec.summary(now);
    s.emit(
        "providers_updated",
        json!({
            "type": "provider_created",
            "id": summary.id,
            "provider": summary.provider,
        }),
    );
    Ok((StatusCode::CREATED, Json(json!({ "provider": summary }))))
}

pub(crate) async fn patch(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(mut patch): Json<ProviderInstancePatch>,
) -> Result<Json<Value>, ApiError> {
    validate_instance_id(&id)?;
    patch.label = patch.label.as_deref().map(validate_label).transpose()?;
    if let Some(name) = &mut patch.display_name {
        if name.trim().is_empty() {
            name.clear();
        } else {
            *name = validate_label(name)?;
        }
    }
    if let Some(color) = &mut patch.accent_color
        && !color.is_empty()
    {
        if !color.starts_with('#')
            || color.len() != 7
            || !color[1..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(ApiError::bad_request(
                "accent_color must be #RRGGBB or empty",
            ));
        }
        color.make_ascii_lowercase();
    }
    // Reconnect reads and replaces a full record. Serialize changes with it
    // so a concurrent display edit cannot be overwritten by an old snapshot.
    let _guard = s.oauth_refresh_locks.lock_for(&id).lock_owned().await;
    let enabled = patch.enabled;
    let lookup_id = id.clone();
    let Some(updated) = s
        .db(move |st| st.update_provider_instance(&lookup_id, &patch))
        .await?
    else {
        s.oauth_refresh_locks.remove(&id);
        return Err(ApiError::not_found("provider instance not found"));
    };

    if enabled == Some(false) {
        s.lease_tokens.revoke_instance(&updated.id);
        s.limits.forget(&updated.id);
    }

    let summary = updated.summary(now_epoch());
    s.emit(
        "providers_updated",
        json!({
            "type": "provider_updated",
            "id": summary.id,
            "provider": summary.provider,
        }),
    );
    Ok(Json(json!({ "provider": summary })))
}

pub(crate) async fn test_provider(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    validate_instance_id(&id)?;
    // A manual check must publish its result before a concurrent reconnect
    // or automatic renewal can replace this session.
    let _guard = s.oauth_refresh_locks.lock_for(&id).lock_owned().await;
    let lookup_id = id.clone();
    let Some(rec) = s.db(move |st| st.get_provider_instance(&lookup_id)).await? else {
        s.oauth_refresh_locks.remove(&id);
        return Err(ApiError::not_found("provider instance not found"));
    };

    let secrets = s.secrets.clone();
    let secret_id = id.clone();
    let provider = rec.provider;
    let secret = tokio::task::spawn_blocking(move || secrets.get(provider, &secret_id))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "secret store read task failed");
            ApiError::internal()
        })?
        .map_err(|e| {
            tracing::error!(error = %e, instance_id = %id, "failed to load provider secret");
            ApiError::internal()
        })?;

    let (ok, message, err_opt) = match secret {
        Some(ProviderSecretPayload::ApiKey { api_key, base_url }) => {
            let client = s.relay_client()?;
            match validate_provider_api_key(client, rec.provider, &api_key, base_url.as_deref())
                .await
            {
                Ok(detail) => (
                    true,
                    detail.unwrap_or_else(|| "API key is valid".to_owned()),
                    None,
                ),
                Err(msg) => (false, msg.clone(), Some(msg)),
            }
        }
        Some(payload @ ProviderSecretPayload::OAuth { .. }) => {
            let now = now_epoch();
            match crate::oauth::refresh_locked(&s, &rec, payload, now).await {
                Ok(fresh) => {
                    let message = if fresh.renewed {
                        "OAuth access token refreshed successfully".to_owned()
                    } else if let Some(expiry) = fresh.expires_at {
                        let mins = expiry.saturating_sub(now) / 60;
                        format!("OAuth session is valid (expires in {mins}m)")
                    } else {
                        "OAuth session is active".to_owned()
                    };
                    (true, message, None)
                }
                Err(msg) => (false, msg.clone(), Some(msg)),
            }
        }
        None => {
            let msg = "provider secret missing from secret store".to_owned();
            (false, msg.clone(), Some(msg))
        }
    };

    let now = now_epoch();
    let health_id = id.clone();
    let health_err = err_opt.clone();
    let refreshed = s
        .db(move |st| {
            st.record_provider_health(&health_id, health_err.as_deref(), now, ok)?;
            st.get_provider_instance(&health_id)
        })
        .await?
        .ok_or_else(|| ApiError::not_found("provider instance not found"))?;

    let summary = refreshed.summary(now);
    s.emit(
        "providers_updated",
        json!({
            "type": "provider_tested",
            "id": summary.id,
            "provider": summary.provider,
            "ok": ok,
        }),
    );
    Ok(Json(json!({
        "ok": ok,
        "message": message,
        "provider": summary,
    })))
}

pub(crate) async fn delete(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    validate_instance_id(&id)?;
    let _guard = s.oauth_refresh_locks.lock_for(&id).lock_owned().await;
    s.lease_tokens.revoke_instance(&id);

    let lookup_id = id.clone();
    let existing = s.db(move |st| st.get_provider_instance(&lookup_id)).await?;

    let Some(rec) = existing else {
        s.oauth_refresh_locks.remove(&id);
        return Ok(Json(json!({ "deleted": false })));
    };

    let secrets = s.secrets.clone();
    let secret_id = id.clone();
    let provider = rec.provider;
    tokio::task::spawn_blocking(move || secrets.delete(provider, &secret_id))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "secret store delete task failed");
            ApiError::internal()
        })?
        .map_err(|e| {
            tracing::error!(error = %e, instance_id = %id, "failed to delete provider secret");
            ApiError::internal()
        })?;

    let delete_id = id.clone();
    let deleted = s
        .db(move |st| st.delete_provider_instance(&delete_id))
        .await?;
    s.oauth_refresh_locks.remove(&id);
    if deleted {
        s.limits.forget(&id);
        if let Ok(mut rates) = s.relay_rates.lock() {
            rates.remove(&id);
        }
        s.emit(
            "providers_updated",
            json!({
                "type": "provider_deleted",
                "id": id,
                "provider": provider,
            }),
        );
    }
    Ok(Json(json!({ "deleted": deleted })))
}

// ---------------------------------------------------------------- worker lease credentials & relay

fn authorized_run(
    store: &factory_store::SqliteStore,
    review: Option<&std::sync::Weak<(String, String)>>,
    run_id: &str,
    worker_id: &str,
) -> Result<bool, factory_store::StoreError> {
    match review {
        Some(scope) => Ok(scope
            .upgrade()
            .is_some_and(|s| s.0 == run_id && s.1 == worker_id)),
        None => store.has_active_lease_for_run(run_id, worker_id),
    }
}

pub(crate) async fn lease_credentials(
    State(s): State<AppState>,
    Path(run_id): Path<Uuid>,
    Json(req): Json<LeaseCredentialRequest>,
) -> Result<Response, ApiError> {
    if !valid_worker_id(&req.worker_id) {
        return Err(ApiError::bad_request(
            "worker_id must be 1-128 chars of [A-Za-z0-9._:-]",
        ));
    }
    let run_id_str = run_id.to_string();
    let now = now_epoch();

    let mut tried = req.tried_instance_ids;
    for _ in 0..32 {
        let check_run = run_id_str.clone();
        let check_worker = req.worker_id.clone();
        let provider = req.provider;
        let tried_snapshot = tried.clone();
        let review = s.local_review.clone();
        let (has_lease, selected) = s
            .db(move |st| {
                let active = authorized_run(st, review.as_ref(), &check_run, &check_worker)?;
                if !active {
                    return Ok((false, None));
                }
                let candidate = match st.select_provider_instance(provider, &tried_snapshot, now)? {
                    Some(rec) => Some(rec),
                    None => st.list_provider_instances()?.into_iter().find(|rec| {
                        rec.provider == provider
                            && rec.enabled
                            && rec.auth_kind == AccountKind::OAuth
                            && rec.cooldown_until.is_none_or(|until| until <= now)
                            && !tried_snapshot.iter().any(|t| t == &rec.id)
                    }),
                };
                Ok((true, candidate))
            })
            .await?;

        if !has_lease {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "worker does not hold an active lease for this run",
            ));
        }

        let Some(rec) = selected else {
            return Ok(StatusCode::NO_CONTENT.into_response());
        };

        let secrets = s.secrets.clone();
        let secret_id = rec.id.clone();
        let secret_provider = rec.provider;
        let payload = tokio::task::spawn_blocking(move || secrets.get(secret_provider, &secret_id))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "secret store read task failed");
                ApiError::internal()
            })?
            .map_err(|e| {
                tracing::error!(error = %e, instance_id = %rec.id, "failed to load provider secret");
                ApiError::internal()
            })?;

        match payload {
            Some(ProviderSecretPayload::ApiKey { .. }) => {
                let (lease_token, expires_at) = s.lease_tokens.issue(
                    run_id_str,
                    req.worker_id,
                    rec.id.clone(),
                    req.provider,
                    now,
                );
                let grant = LeaseCredentialGrant::CoordinatorProxy {
                    instance_id: rec.id,
                    provider: req.provider,
                    relay_path: format!("/api/v1/worker/proxy/{}", provider_segment(req.provider)),
                    lease_token,
                    expires_at,
                };
                return Ok(Json(grant).into_response());
            }
            Some(ProviderSecretPayload::OAuth {
                access_token,
                refresh_token,
                id_token,
                account_id,
                expires_at,
                extra,
            }) => {
                let needs_refresh = expires_at
                    .is_none_or(|exp| exp <= now.saturating_add(refresh_window_sec(rec.provider)));
                if needs_refresh {
                    if refresh_token
                        .as_deref()
                        .is_some_and(|t| !t.trim().is_empty())
                    {
                        match ensure_fresh_oauth_token(&s, &rec, now).await {
                            Ok(fresh) => {
                                let grant = LeaseCredentialGrant::ManagedAccessToken {
                                    instance_id: rec.id,
                                    provider: req.provider,
                                    access_token: fresh.access_token,
                                    id_token: fresh.id_token,
                                    account_id: fresh.account_id,
                                    email: fresh.email.or(rec.display_identity),
                                    token_mode: fresh.token_mode,
                                    expires_at: fresh
                                        .expires_at
                                        .unwrap_or_else(|| now.saturating_add(LEASE_TOKEN_TTL_SEC)),
                                };
                                return Ok(Json(grant).into_response());
                            }
                            Err(err_msg) => {
                                tracing::warn!(
                                    instance_id = %rec.id,
                                    provider = ?rec.provider,
                                    error = %err_msg,
                                    "OAuth token refresh failed; skipping candidate instance"
                                );
                                tried.push(rec.id);
                                continue;
                            }
                        }
                    }
                    if expires_at.is_some_and(|exp| exp <= now) {
                        let health_id = rec.id.clone();
                        let _ = s
                            .db(move |st| {
                                st.record_provider_health(
                                    &health_id,
                                    Some(
                                        "OAuth access token expired and no refresh token is stored",
                                    ),
                                    now,
                                    false,
                                )
                            })
                            .await;
                        tried.push(rec.id);
                        continue;
                    }
                }
                let (token_mode, grant_id_token) =
                    managed_oauth_token_mode_and_id_token(req.provider, &extra, id_token);
                let grant = LeaseCredentialGrant::ManagedAccessToken {
                    instance_id: rec.id,
                    provider: req.provider,
                    access_token,
                    id_token: grant_id_token,
                    account_id,
                    email: rec.display_identity,
                    token_mode,
                    expires_at: expires_at
                        .unwrap_or_else(|| now.saturating_add(LEASE_TOKEN_TTL_SEC)),
                };
                return Ok(Json(grant).into_response());
            }
            None => {
                tracing::warn!(
                    instance_id = %rec.id,
                    provider = ?rec.provider,
                    "skipping provider instance with missing secret file"
                );
                tried.push(rec.id);
            }
        }
    }

    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(crate) async fn lease_quota_hit(
    State(s): State<AppState>,
    Path(run_id): Path<Uuid>,
    Json(req): Json<LeaseQuotaHitRequest>,
) -> Result<Json<Value>, ApiError> {
    if !valid_worker_id(&req.worker_id) {
        return Err(ApiError::bad_request(
            "worker_id must be 1-128 chars of [A-Za-z0-9._:-]",
        ));
    }
    validate_instance_id(&req.instance_id)?;
    let run_id_str = run_id.to_string();
    let now = now_epoch();
    let cooldown_until = match req.resets_at {
        Some(ts) if ts > now => ts.clamp(
            now.saturating_add(1),
            now.saturating_add(MAX_COOLDOWN_SEC as i64),
        ),
        _ => {
            let cooldown_sec = req
                .cooldown_sec
                .unwrap_or(DEFAULT_COOLDOWN_SEC)
                .clamp(1, MAX_COOLDOWN_SEC) as i64;
            now.saturating_add(cooldown_sec)
        }
    };
    let reason = sanitize_reason(req.reason.as_deref());
    let worker_id = req.worker_id;
    let instance_id = req.instance_id;
    let instance_for_db = instance_id.clone();

    let review = s.local_review.clone();
    let (has_lease, updated) = s
        .db(move |st| {
            let active = authorized_run(st, review.as_ref(), &run_id_str, &worker_id)?;
            if !active {
                return Ok((false, false));
            }
            let ok =
                st.record_provider_cooldown(&instance_for_db, cooldown_until, reason.as_deref())?;
            Ok((true, ok))
        })
        .await?;

    if !has_lease {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "worker does not hold an active lease for this run",
        ));
    }
    if !updated {
        return Err(ApiError::not_found("provider instance not found"));
    }

    s.emit(
        "providers_updated",
        json!({
            "type": "provider_cooldown",
            "id": instance_id,
            "cooldown_until": cooldown_until,
        }),
    );
    Ok(Json(
        json!({ "ok": true, "cooldown_until": cooldown_until }),
    ))
}

pub(crate) async fn lease_defer_quota(
    State(s): State<AppState>,
    Path(run_id): Path<Uuid>,
    Json(req): Json<LeaseQuotaDeferRequest>,
) -> Result<Json<Value>, ApiError> {
    if !valid_worker_id(&req.worker_id) {
        return Err(ApiError::bad_request(
            "worker_id must be 1-128 chars of [A-Za-z0-9._:-]",
        ));
    }
    if req.retry_after <= 0 {
        return Err(ApiError::bad_request(
            "retry_after must be a positive Unix epoch timestamp",
        ));
    }
    let reason = sanitize_reason(req.reason.as_deref())
        .unwrap_or_else(|| "provider quota exhausted".to_owned());
    let worker_id = req.worker_id;
    let lease_token = req.lease_token;
    let retry_after = req.retry_after;

    let store = s.store.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<Option<i64>, StoreError> {
        let Some(run) = store.get_run(run_id)? else {
            return Ok(None);
        };
        let lease = Lease {
            worktree_key: run.request.worktree_key,
            run_id,
            worker_id,
            token: lease_token,
            acquired_at: 0,
            expires_at: 0,
        };
        let clamped = store.defer_run_for_quota(run_id, &lease, retry_after, &reason)?;
        Ok(Some(clamped))
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "store task failed");
        ApiError::internal()
    })?;

    let clamped = match outcome {
        Ok(Some(clamped)) => clamped,
        Ok(None) => return Err(ApiError::not_found("run not found")),
        Err(StoreError::LostLease) => {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "worker does not hold an active lease for this run",
            ));
        }
        Err(err) => return Err(ApiError::from(err)),
    };

    s.emit(
        "run_updated",
        json!({
            "type": "run_quota_deferred",
            "run_id": run_id.to_string(),
            "retry_after": clamped,
        }),
    );
    Ok(Json(json!({
        "deferred": true,
        "run_id": run_id.to_string(),
        "retry_after": clamped,
    })))
}

fn candidate_lease_tokens(provider: AgentCli, headers: &HeaderMap) -> [Option<&str>; 3] {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let x_api_key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let x_goog = headers
        .get("x-goog-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| !t.is_empty());
    match provider {
        AgentCli::Codex => [bearer, x_api_key, x_goog],
        AgentCli::Claude => [x_api_key, bearer, x_goog],
        AgentCli::Antigravity => [x_goog, bearer, x_api_key],
    }
}

pub(crate) async fn proxy_relay(
    State(s): State<AppState>,
    Path((provider_seg, sub_path)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(provider) = parse_provider_segment(&provider_seg) else {
        return ApiError::not_found("unknown relay provider").into_response();
    };

    let now = now_epoch();
    let token = candidate_lease_tokens(provider, &headers)
        .into_iter()
        .flatten()
        .find_map(|candidate| s.lease_tokens.lookup(candidate, now));

    let Some(active) = token else {
        return ApiError::new(StatusCode::UNAUTHORIZED, "missing or invalid lease token")
            .into_response();
    };
    if active.provider != provider {
        return ApiError::new(StatusCode::UNAUTHORIZED, "lease token provider mismatch")
            .into_response();
    }

    let check_run = active.run_id.clone();
    let check_worker = active.worker_id.clone();
    let check_instance = active.instance_id.clone();
    let review = s.local_review.clone();
    let lease_and_instance = match s
        .db(move |st| {
            let has_lease = authorized_run(st, review.as_ref(), &check_run, &check_worker)?;
            if !has_lease {
                return Ok((false, None));
            }
            let rec = st.get_provider_instance(&check_instance)?;
            Ok((true, rec))
        })
        .await
    {
        Ok(res) => res,
        Err(err) => return err.into_response(),
    };

    let (has_lease, rec) = lease_and_instance;
    if !has_lease {
        return ApiError::new(StatusCode::FORBIDDEN, "run lease is no longer active")
            .into_response();
    }
    let Some(rec) = rec.filter(|r| r.enabled && r.provider == provider) else {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "provider instance is disabled or unavailable",
        )
        .into_response();
    };

    let secrets = s.secrets.clone();
    let secret_id = active.instance_id.clone();
    let secret = match tokio::task::spawn_blocking(move || secrets.get(provider, &secret_id)).await
    {
        Ok(Ok(payload)) => payload,
        Ok(Err(e)) => {
            tracing::error!(error = %e, instance_id = %active.instance_id, "failed to load secret for relay");
            return ApiError::internal().into_response();
        }
        Err(e) => {
            tracing::error!(error = %e, "secret store relay task failed");
            return ApiError::internal().into_response();
        }
    };

    let Some(ProviderSecretPayload::ApiKey { api_key, base_url }) = secret else {
        return ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "provider API key credentials unavailable",
        )
        .into_response();
    };

    let client = match s.relay_client() {
        Ok(client) => client,
        Err(err) => return err.into_response(),
    };
    let target = RelayTarget {
        provider: rec.provider,
        api_key,
        custom_base_url: base_url,
    };
    let response = relay_provider_request(
        client,
        &target,
        method,
        &sub_path,
        uri.query(),
        &headers,
        body,
    )
    .await;
    let source = match provider {
        AgentCli::Codex => factory_proxy::Provider::OpenAi,
        AgentCli::Claude => factory_proxy::Provider::Anthropic,
        AgentCli::Antigravity => return response,
    };
    if let Some(sample) = factory_proxy::rate_limit_snapshot(source, response.headers())
        && let Ok(mut rates) = s.relay_rates.lock()
    {
        rates.retain(|_, old| sample.observed_at - old.observed_at <= RATE_SAMPLE_TTL_SEC);
        rates.insert(rec.id, sample);
    }
    response
}

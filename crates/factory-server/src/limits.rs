//! Subscription limits belong to a Settings connection, independent of worker availability.
mod credits;
pub(super) use credits::read_reset_credits;

use crate::{ApiError, AppState, oauth, providers::now_epoch};
use factory_core::{
    AccountKind, AgentCli, PlanUsageWindow, PlanWindowKind, ProviderInstanceRecord,
    ProviderPlanLimits, ProviderResetCredits, ProviderSecretPayload, Uuid,
    decode_jwt_claims_unverified, parse_claude_limits, parse_codex_snapshot,
};
use factory_store::LimitsReport;
use futures_util::{StreamExt, stream};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

const POLL_INTERVAL: Duration = Duration::from_secs(300);
const MAX_AGE: i64 = 600;
const MAX_RESPONSE: usize = 1024 * 1024;
const UNAVAILABLE: &str = "Usage is temporarily unavailable.";
const NO_WINDOWS: &str = "The provider did not report any quota windows.";
const CODEX_USAGE: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_CREDITS: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const CLAUDE_USAGE: &str = "https://api.anthropic.com/api/oauth/usage";
const CLAUDE_CREDITS: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1";

#[derive(Default)]
struct Slot {
    plan: Option<ProviderPlanLimits>,
    // A worker can observe newer windows, but only a coordinator read can
    // update the credit balance or extend its lifetime.
    credits: Option<(i64, ProviderResetCredits)>,
    polled: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: Mutex<BTreeMap<String, Arc<Mutex<Slot>>>>,
    sweep: tokio::sync::Mutex<()>,
    changed: Notify,
    // Integration fixtures must never send a token to the network.
    #[cfg(test)]
    pub(super) origin: std::sync::OnceLock<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn recent(plan: &ProviderPlanLimits, now: i64) -> bool {
    (-30..=MAX_AGE).contains(&now.saturating_sub(plan.checked_at))
}

impl Cache {
    pub(super) fn forget(&self, id: &str) {
        self.invalidate(id);
        self.changed.notify_one();
    }

    pub(super) fn invalidate(&self, id: &str) {
        // Any in-flight request will finish into a detached slot.
        lock(&self.entries).remove(id);
    }

    fn slot(&self, id: &str) -> Arc<Mutex<Slot>> {
        lock(&self.entries)
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    pub(super) fn observe(
        &self,
        plans: Vec<ProviderPlanLimits>,
        records: &[ProviderInstanceRecord],
    ) {
        let now = now_epoch();
        for mut plan in plans {
            plan.reset_credits = None;
            let Some(id) = plan.instance_id.as_deref() else {
                continue;
            };
            if !plan.is_valid()
                || !recent(&plan, now)
                || plan.error.is_some()
                || plan.windows.is_empty()
                || !records.iter().any(|r| {
                    r.enabled
                        && r.auth_kind == AccountKind::OAuth
                        && r.id == id
                        && r.provider == plan.provider
                        && r.last_refreshed_at.unwrap_or(r.created_at) <= plan.checked_at
                })
            {
                continue;
            }
            let entry = self.slot(id);
            let mut slot = lock(&entry);
            if slot
                .plan
                .as_ref()
                .is_none_or(|p| p.error.is_some() || plan.checked_at > p.checked_at)
            {
                slot.plan = Some(plan);
            }
        }
    }

    pub(super) fn populate(&self, report: &mut LimitsReport) {
        let entries = lock(&self.entries);
        for row in &mut report.provider_instances {
            let instance = &row.instance;
            if instance.enabled
                && instance.auth_kind == AccountKind::OAuth
                && let Some(slot) = entries.get(&instance.id)
            {
                let slot = lock(slot);
                row.plan_limits = slot
                    .plan
                    .as_ref()
                    .filter(|plan| {
                        plan.provider == instance.provider && recent(plan, report.sampled_at)
                    })
                    .cloned();
                if let Some(plan) = row.plan_limits.as_mut()
                    && plan.error.is_none()
                    && let Some((at, credits)) = &slot.credits
                    && report.sampled_at.saturating_sub(*at) <= MAX_AGE
                    && credits
                        .next_expires_at
                        .is_none_or(|t| t > report.sampled_at)
                {
                    plan.reset_credits = Some(credits.clone());
                }
            }
        }
    }
}

pub(super) async fn poll_loop(s: AppState) {
    let mut stop = s.shutdown.subscribe();
    loop {
        tokio::select! {
            _ = stop.wait_for(|v| *v) => break,
            result = refresh(&s, false) => {
                if result.is_err() {
                    tracing::warn!("could not refresh managed subscription usage");
                }
            }
        }
        tokio::select! {
            _ = stop.wait_for(|v| *v) => break,
            _ = s.limits.changed.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(30)) => {},
        }
    }
}

pub(super) async fn refresh(s: &AppState, force: bool) -> Result<usize, ApiError> {
    let requested = Instant::now();
    let _sweep = s.limits.sweep.lock().await;
    if s.is_draining() || *s.shutdown.borrow() {
        return Ok(0);
    }
    #[cfg(test)]
    if s.limits.origin.get().is_none() {
        return Ok(0);
    }
    let records = s.db(|st| st.list_provider_instances()).await?;
    let due: Vec<_> = records
        .into_iter()
        .filter(|r| r.enabled && r.auth_kind == AccountKind::OAuth)
        .filter_map(|r| {
            let slot = s.limits.slot(&r.id);
            let polled = lock(&slot).polled;
            if polled.is_some_and(|at| at >= requested || (!force && at.elapsed() < POLL_INTERVAL))
            {
                return None;
            }
            Some((r, slot))
        })
        .collect();
    let count = due.len();
    stream::iter(due)
        .for_each_concurrent(4, |(rec, slot)| async move {
            let result = fetch(s, &rec).await;
            let now = now_epoch();
            let mut slot = lock(&slot);
            slot.polled = Some(Instant::now());
            let plan = match result {
                Ok(mut plan) => {
                    slot.credits = plan.reset_credits.take().map(|credits| (now, credits));
                    plan
                }
                Err(message) => {
                    // A transient outage should not wipe a newer successful managed observation.
                    if slot
                        .plan
                        .as_ref()
                        .is_some_and(|p| p.error.is_none() && recent(p, now))
                    {
                        return;
                    }
                    ProviderPlanLimits {
                        provider: rec.provider,
                        instance_id: Some(rec.id),
                        checked_at: now,
                        plan_type: None,
                        windows: vec![],
                        monthly_zero_cap: false,
                        reset_credits: None,
                        error: Some(message.into()),
                    }
                }
            };
            if slot
                .plan
                .as_ref()
                .is_none_or(|p| p.error.is_some() || plan.checked_at >= p.checked_at)
            {
                slot.plan = Some(plan);
            }
        })
        .await;
    Ok(count)
}

type UsageResult<T> = Result<T, &'static str>;

pub(super) fn credit_headers(
    req: reqwest::RequestBuilder,
    provider: AgentCli,
    account: Option<&str>,
) -> reqwest::RequestBuilder {
    match provider {
        AgentCli::Codex => {
            let req = req
                .header("OpenAI-Beta", "codex-1")
                .header("Originator", "Codex Desktop")
                .header("Content-Type", "application/json");
            match account {
                Some(id) => req.header("ChatGPT-Account-Id", id),
                None => req,
            }
        }
        AgentCli::Claude => req.header("anthropic-beta", "oauth-2025-04-20"),
        AgentCli::Antigravity => req,
    }
}

async fn request(
    s: &AppState,
    url: &'static str,
    token: &str,
    account: Option<&str>,
) -> UsageResult<Value> {
    // Only call the fixed provider endpoints below, with redirects disabled. Never derive
    // an origin from a stored credential, worker report, or response body.
    let client = s.relay_client().map_err(|_| UNAVAILABLE)?;
    #[cfg(test)]
    let req = {
        let suffix = url
            .strip_prefix("https://chatgpt.com")
            .or_else(|| url.strip_prefix("https://api.anthropic.com"))
            .ok_or(UNAVAILABLE)?;
        client.get(format!(
            "{}{suffix}",
            s.limits.origin.get().ok_or(UNAVAILABLE)?
        ))
    };
    #[cfg(not(test))]
    let req = client.get(url);
    let req = match url {
        CLAUDE_USAGE | CLAUDE_CREDITS => credit_headers(req, AgentCli::Claude, None),
        CODEX_CREDITS => credit_headers(req, AgentCli::Codex, account),
        CODEX_USAGE => match account {
            Some(id) => req.header("ChatGPT-Account-Id", id),
            None => req,
        },
        _ => return Err(UNAVAILABLE),
    };
    let response = req
        .bearer_auth(token)
        .header("Accept", "application/json")
        .header("User-Agent", concat!("factory/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(if url == CODEX_CREDITS {
            2
        } else {
            8
        }))
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?;
    match response.status().as_u16() {
        200 => {}
        401 | 403 => return Err("The provider denied access to usage for this connection."),
        429 => return Err("Usage refresh is rate limited. Try again later."),
        _ => return Err(UNAVAILABLE),
    }
    read_json_response(response).await
}

pub(super) async fn read_json_response(mut response: reqwest::Response) -> UsageResult<Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
        if bytes.len() + chunk.len() > MAX_RESPONSE {
            return Err(UNAVAILABLE);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
}

pub(super) fn claude_organization(account_id: Option<&str>) -> Option<Uuid> {
    Uuid::parse_str(account_id?).ok().filter(|id| !id.is_nil())
}

async fn fetch(s: &AppState, rec: &ProviderInstanceRecord) -> UsageResult<ProviderPlanLimits> {
    // Rotation is owned by the renewal loop. Sampling must never consume another
    // refresh token or race a reconnect while reading credentials.
    let (token, account, expiry, can_redeem) = {
        let _guard = s.oauth_refresh_locks.lock_for(&rec.id).lock_owned().await;
        let ProviderSecretPayload::OAuth {
            access_token,
            account_id,
            expires_at,
            extra,
            id_token,
            ..
        } = oauth::read_oauth_secret(s, rec)
            .await
            .map_err(|_| UNAVAILABLE)?
        else {
            return Err(UNAVAILABLE);
        };
        if oauth::renewal_rejected(&extra) {
            return Err("Reconnect this account in Settings → Providers.");
        }
        if expires_at.is_some_and(|t| t <= now_epoch()) || access_token.trim().is_empty() {
            return Err("Check this connection in Settings → Providers.");
        }
        let can_redeem = rec
            .account_fingerprint
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
            && (rec.provider != AgentCli::Claude
                || claude_organization(account_id.as_deref()).is_some());
        // ChatGPT token sharing authorizes model calls, not the subscription dashboard.
        // Preserve any fresh quota reported by a managed turn without polling this endpoint.
        let account = if rec.provider == AgentCli::Codex {
            if oauth::codex_token_sharing(&extra) {
                return Err(
                    "ChatGPT token sharing does not include plan limits. Reconnect with a device code in Settings → Providers to see limits here.",
                );
            }
            codex_account(&access_token, id_token.as_deref(), account_id)
        } else {
            None
        };
        (access_token, account, expires_at, can_redeem)
    };
    let mut plan = match rec.provider {
        AgentCli::Codex | AgentCli::Claude => {
            let codex = rec.provider == AgentCli::Codex;
            let url = if codex { CODEX_USAGE } else { CLAUDE_USAGE };
            let (usage, credits) = tokio::join!(
                request(s, url, &token, account.as_deref()),
                read_reset_credits(s, rec.provider, &token, account.as_deref())
            );
            let data = usage?;
            let mut plan = if codex {
                let mut rates = data["rate_limit"].clone();
                if !rates.is_object() {
                    return Err(NO_WINDOWS);
                }
                rates["plan_type"] = data["plan_type"].clone();
                parse_codex_snapshot(&rates, now_epoch())
            } else {
                parse_claude_limits(&data, data.get("subscription_type"), now_epoch(), false)
            }
            .ok_or(NO_WINDOWS)?;
            // The optional credits endpoint can be unavailable even for a valid plan.
            plan.reset_credits = credits.ok().flatten();
            if !can_redeem && let Some(balance) = &mut plan.reset_credits {
                // A balance can still be shown without an actionable account identity.
                balance.next_credit_id = None;
                balance.options.clear();
            }
            plan
        }
        AgentCli::Antigravity => {
            let data = oauth::antigravity::usage(s, &token, expiry).await?;
            antigravity_plan(&data)?
        }
    };
    plan.instance_id = Some(rec.id.clone());
    if plan
        .plan_type
        .as_ref()
        .is_some_and(|name| name.contains(&token))
        || plan
            .windows
            .iter()
            .any(|w| w.id.contains(&token) || w.label.contains(&token))
    {
        return Err(UNAVAILABLE);
    }
    if plan.windows.is_empty() || !plan.is_valid() {
        return Err(NO_WINDOWS);
    }
    Ok(plan)
}

// The stored identity can be a generic OAuth subject or organization. Neither is a
// ChatGPT workspace. Use the token's workspace claim when available.
pub(super) fn codex_account(
    access: &str,
    id_token: Option<&str>,
    mut stored: Option<String>,
) -> Option<String> {
    for token in std::iter::once(access).chain(id_token) {
        let Some(claims) = decode_jwt_claims_unverified(token) else {
            continue;
        };
        if let Some(id) = claims["https://api.openai.com/auth"]["chatgpt_account_id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
        {
            return Some(id.to_owned());
        }
        if stored
            .as_deref()
            .is_some_and(|id| claims["sub"] == id || claims["org_id"] == id)
        {
            stored = None;
        }
    }
    stored
}

fn antigravity_plan(data: &Value) -> UsageResult<ProviderPlanLimits> {
    if data["status"] != "SUCCESS" || data["command"]["name"] != "usage" {
        return Err(UNAVAILABLE);
    }
    let mut windows = Vec::new();
    for group in data["command"]["data"]["groups"]
        .as_array()
        .ok_or(NO_WINDOWS)?
    {
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            if bucket["disabled"] == true {
                continue;
            }
            let Some(id) = bucket["id"].as_str() else {
                continue;
            };
            let family = match id.split_once('-') {
                Some(("gemini", _)) => "Gemini",
                Some(("3p", _)) => "Claude & GPT",
                _ => continue,
            };
            let (kind, mins, label) = match bucket["window"].as_str() {
                Some("weekly") => (PlanWindowKind::Weekly, 7 * 24 * 60, "Weekly"),
                Some("5h") => (PlanWindowKind::Session, 300, "Session"),
                _ => continue,
            };
            let Some(left) = bucket["remaining_fraction"]
                .as_f64()
                .filter(|f| (0.0..=1.0).contains(f))
            else {
                continue;
            };
            windows.push(PlanUsageWindow {
                id: id.to_owned(),
                label: format!("{label} · {family}"),
                kind,
                used_percent: (1.0 - left) * 100.0,
                window_duration_mins: Some(mins),
                resets_at: bucket["reset_time"]
                    .as_str()
                    .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                    .map(|t| t.timestamp()),
            });
        }
    }
    Ok(ProviderPlanLimits {
        provider: AgentCli::Antigravity,
        instance_id: None,
        plan_type: None,
        checked_at: now_epoch(),
        windows,
        monthly_zero_cap: false,
        reset_credits: None,
        error: None,
    })
}

#[test]
fn codex_usage_only_sends_an_account_id_for_the_chatgpt_workspace() {
    let jwt = |body: &str| format!("a.{}.c", factory_core::base64url_encode(body.as_bytes()));
    let subject = jwt(r#"{"sub":"subject","org_id":"org"}"#);
    let workspace = jwt(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"workspace"}}"#);
    assert_eq!(codex_account(&subject, None, Some("subject".into())), None);
    assert_eq!(codex_account(&subject, None, Some("org".into())), None);
    assert_eq!(
        codex_account(&subject, Some(&workspace), Some("subject".into())).as_deref(),
        Some("workspace")
    );
    assert_eq!(
        codex_account("opaque", None, Some("stored".into())).as_deref(),
        Some("stored")
    );
}

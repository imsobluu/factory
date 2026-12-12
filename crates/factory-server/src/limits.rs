//! Subscription limits belong to a Settings connection, independent of worker availability.
use crate::{ApiError, AppState, oauth, providers::now_epoch};
use factory_core::{
    AccountKind, AgentCli, PlanUsageWindow, PlanWindowKind, ProviderInstanceRecord,
    ProviderPlanLimits, ProviderSecretPayload, parse_claude_limits, parse_codex_snapshot,
};
use factory_store::LimitsReport;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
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

#[derive(Default)]
struct Slot {
    plan: Option<ProviderPlanLimits>,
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
        // Any in-flight request will finish into a detached slot.
        lock(&self.entries).remove(id);
        self.changed.notify_one();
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
        for plan in plans {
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
                row.plan_limits = lock(slot)
                    .plan
                    .as_ref()
                    .filter(|plan| {
                        plan.provider == instance.provider && recent(plan, report.sampled_at)
                    })
                    .cloned();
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
                Ok(plan) => plan,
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

async fn request(
    s: &AppState,
    url: &'static str,
    token: &str,
    account: Option<&str>,
    body: Option<Value>,
) -> UsageResult<Value> {
    // Only call the fixed provider endpoints below, with redirects disabled. Never derive
    // an origin from a stored credential, worker report, or response body.
    #[cfg(test)]
    let url = format!(
        "{}{}",
        s.limits.origin.get().ok_or(UNAVAILABLE)?,
        reqwest::Url::parse(url).map_err(|_| UNAVAILABLE)?.path()
    );
    #[cfg(test)]
    let url = url.as_str();
    let client = s.relay_client().map_err(|_| UNAVAILABLE)?;
    let mut req = match body {
        Some(json) => client.post(url).json(&json),
        None => client.get(url),
    };
    if let Some(account) = account {
        req = req.header("ChatGPT-Account-Id", account);
    }
    if url.ends_with("/api/oauth/usage") {
        req = req.header("anthropic-beta", "oauth-2025-04-20");
    }
    let mut response = req
        .bearer_auth(token)
        .header("Accept", "application/json")
        .header("User-Agent", concat!("factory/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?;
    match response.status().as_u16() {
        200 => {}
        401 | 403 => return Err("The provider denied access to usage for this connection."),
        429 => return Err("Usage refresh is rate limited. Try again later."),
        _ => return Err(UNAVAILABLE),
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
        if bytes.len() + chunk.len() > MAX_RESPONSE {
            return Err(UNAVAILABLE);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
}

async fn fetch(s: &AppState, rec: &ProviderInstanceRecord) -> UsageResult<ProviderPlanLimits> {
    // Rotation is owned by the renewal loop. Sampling must never consume another
    // refresh token or race a reconnect while reading credentials.
    let (token, account) = {
        let _guard = s.oauth_refresh_locks.lock_for(&rec.id).lock_owned().await;
        let ProviderSecretPayload::OAuth {
            access_token,
            account_id,
            expires_at,
            ..
        } = oauth::read_oauth_secret(s, rec)
            .await
            .map_err(|_| UNAVAILABLE)?
        else {
            return Err(UNAVAILABLE);
        };
        if expires_at.is_some_and(|t| t <= now_epoch()) || access_token.trim().is_empty() {
            return Err("Check this connection in Settings → Providers.");
        }
        (access_token, account_id)
    };
    let plan = match rec.provider {
        AgentCli::Codex => {
            let data = request(
                s,
                "https://chatgpt.com/backend-api/wham/usage",
                &token,
                account.as_deref(),
                None,
            )
            .await?;
            let mut rates = data["rate_limit"].clone();
            if !rates.is_object() {
                return Err(NO_WINDOWS);
            }
            rates["plan_type"] = data["plan_type"].clone();
            parse_codex_snapshot(&rates, now_epoch())
        }
        AgentCli::Claude => {
            let data = request(
                s,
                "https://api.anthropic.com/api/oauth/usage",
                &token,
                None,
                None,
            )
            .await?;
            parse_claude_limits(&data, data.get("subscription_type"), now_epoch(), false)
        }
        AgentCli::Antigravity => {
            let metadata = json!({
                "ideType": "ANTIGRAVITY",
                "platform": "PLATFORM_UNSPECIFIED",
                "pluginType": "GEMINI"
            });
            let setup = request(
                s,
                "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
                &token,
                None,
                Some(json!({"metadata": metadata})),
            )
            .await?;
            let project = &setup["cloudaicompanionProject"];
            let body = project
                .as_str()
                .or_else(|| project["id"].as_str())
                .map_or_else(|| json!({}), |id| json!({"project": id}));
            let data = request(
                s,
                "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary",
                &token,
                None,
                Some(body),
            )
            .await?;
            antigravity(&data, &setup)
        }
    };
    let mut plan = plan.ok_or(NO_WINDOWS)?;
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

fn antigravity(data: &Value, setup: &Value) -> Option<ProviderPlanLimits> {
    let mut windows = Vec::new();
    for group in data
        .get("response")
        .unwrap_or(data)
        .get("groups")?
        .as_array()?
    {
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let Some(id) = bucket["bucketId"].as_str() else {
                continue;
            };
            let (group, period) = match id.split_once('-') {
                Some(("gemini", period)) => ("Gemini", period),
                Some(("3p", period)) => ("Claude & GPT", period),
                _ => continue,
            };
            let (kind, mins, label) = match period {
                "weekly" => (PlanWindowKind::Weekly, 7 * 24 * 60, "Weekly"),
                "5h" => (PlanWindowKind::Session, 300, "Session"),
                _ => continue,
            };
            let remaining = &bucket["remaining"];
            let fraction = remaining
                .get("remainingFraction")
                .or_else(|| bucket.get("remainingFraction"))
                .or_else(|| {
                    (remaining["case"] == "remainingFraction").then_some(&remaining["value"])
                });
            let Some(left) = fraction
                .and_then(Value::as_f64)
                .filter(|f| (0.0..=1.0).contains(f))
            else {
                continue;
            };
            windows.push(PlanUsageWindow {
                id: id.into(),
                label: format!("{label} · {group}"),
                kind,
                used_percent: (1.0 - left) * 100.0,
                window_duration_mins: Some(mins),
                resets_at: bucket["resetTime"]
                    .as_str()
                    .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                    .map(|t| t.timestamp()),
            });
        }
    }
    let plan_type = ["paidTier", "currentTier"]
        .iter()
        .find_map(|key| setup[key]["name"].as_str())
        .map(str::to_owned);
    Some(ProviderPlanLimits {
        provider: AgentCli::Antigravity,
        instance_id: None,
        plan_type,
        checked_at: now_epoch(),
        windows,
        error: None,
    })
}

//! Live subscription plan-limits prober for installed provider CLIs.
//!
//! Uses only official CLI protocols (zero tokens consumed, zero private API scraping):
//! - Codex: `codex app-server` JSON-RPC `account/rateLimits/read`
//! - Claude: `claude -p --input-format stream-json --output-format stream-json --verbose --setting-sources ""` control request `get_usage`
//! - Antigravity: `agy usage --json`
//!
//! Window mapping and pace conventions adapted from `pingdotgg/t3code` (MIT License).

use factory_core::{AgentCli, PlanUsageWindow, PlanWindowKind, ProviderPlanLimits, sha256};
use factory_sandbox::find_on_path;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

static DEFAULT_MODELS: OnceLock<Mutex<BTreeMap<AgentCli, String>>> = OnceLock::new();

fn record_default_model(cli: AgentCli, model: String) {
    let trimmed = model.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
        return;
    }
    if let Ok(mut map) = DEFAULT_MODELS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
    {
        map.insert(cli, trimmed.to_owned());
    }
}

/// Returns the default model last observed for `cli` during plan-limits probing, if any.
pub fn cached_default_model(cli: AgentCli) -> Option<String> {
    DEFAULT_MODELS
        .get()
        .and_then(|lock| lock.lock().ok())
        .and_then(|map| map.get(&cli).cloned())
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_MINS: u32 = 5 * 60;
const WEEK_MINS: u32 = 7 * 24 * 60;
const MONTH_MINS: u32 = 30 * 24 * 60;

fn now_epoch_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn account_fingerprint(
    provider: AgentCli,
    email: &str,
    workspace: Option<&str>,
) -> Option<String> {
    let email = email.trim().to_ascii_lowercase();
    if email.is_empty() {
        return None;
    }
    let mut input = format!("{}:{email}", provider.binary());
    if let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty()) {
        input.push(':');
        input.push_str(&ws.to_ascii_lowercase());
    }
    let digest = sha256(input.as_bytes());
    Some(format!("acct_{}", &digest[..16]))
}

fn clamp_percent(value: f64) -> f64 {
    if !value.is_finite() {
        0.0
    } else {
        value.clamp(0.0, 100.0)
    }
}

fn parse_reset_epoch(value: Option<&Value>) -> Option<i64> {
    let val = value?;
    if let Some(n) = val.as_i64() {
        return (n > 0).then_some(n);
    }
    if let Some(n) = val.as_f64() {
        return (n.is_finite() && n > 0.0).then_some(n as i64);
    }
    if let Some(s) = val.as_str()
        && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
    {
        let ts = dt.timestamp();
        return (ts > 0).then_some(ts);
    }
    None
}

fn kind_for_duration(mins: u32) -> PlanWindowKind {
    if mins >= MONTH_MINS {
        PlanWindowKind::Monthly
    } else if mins >= WEEK_MINS {
        PlanWindowKind::Weekly
    } else {
        PlanWindowKind::Session
    }
}

fn label_for_kind(kind: PlanWindowKind) -> &'static str {
    match kind {
        PlanWindowKind::Session => "Session",
        PlanWindowKind::Weekly => "Weekly",
        PlanWindowKind::Monthly => "Monthly",
        PlanWindowKind::Other => "Quota",
    }
}

/// Probe all installed CLIs concurrently for their current plan usage limits.
pub async fn probe_installed_plan_limits(installed: &[AgentCli]) -> Vec<ProviderPlanLimits> {
    let mut set = tokio::task::JoinSet::new();
    for &cli in installed {
        set.spawn(async move {
            let checked_at = now_epoch_sec();
            match cli {
                AgentCli::Codex => probe_codex(checked_at).await,
                AgentCli::Claude => probe_claude(checked_at).await,
                AgentCli::Antigravity => probe_antigravity(checked_at).await,
            }
        });
    }
    let mut results = Vec::new();
    while let Some(joined) = set.join_next().await {
        if let Ok(Some(limit)) = joined
            && limit.is_valid()
        {
            results.push(limit);
        }
    }
    results.sort_by_key(|entry| entry.provider);
    results
}

fn resolve_cli_bin(cli: AgentCli) -> PathBuf {
    find_on_path(cli.binary()).unwrap_or_else(|| PathBuf::from(cli.binary()))
}

async fn probe_codex(checked_at: i64) -> Option<ProviderPlanLimits> {
    let run = async {
        let mut child = Command::new(resolve_cli_bin(AgentCli::Codex))
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"factory","version":"0.1.0"}}}"#;
        let read = r#"{"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":{}}"#;
        let models = r#"{"jsonrpc":"2.0","id":3,"method":"model/list","params":{}}"#;
        let account = r#"{"jsonrpc":"2.0","id":4,"method":"account/read","params":{}}"#;
        stdin.write_all(init.as_bytes()).await.ok()?;
        stdin.write_all(b"\n").await.ok()?;
        stdin.write_all(read.as_bytes()).await.ok()?;
        stdin.write_all(b"\n").await.ok()?;
        stdin.write_all(models.as_bytes()).await.ok()?;
        stdin.write_all(b"\n").await.ok()?;
        stdin.write_all(account.as_bytes()).await.ok()?;
        stdin.write_all(b"\n").await.ok()?;
        let _ = stdin.flush().await;

        let mut lines = BufReader::new(stdout).lines();
        let mut limits = None;
        let mut account_id = None;
        let mut got_limits = false;
        let mut got_models = false;
        let mut got_account = false;
        for _ in 0..64 {
            let Some(line) = lines.next_line().await.ok()? else {
                break;
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match value.get("id").and_then(Value::as_i64) {
                Some(2) => {
                    limits = parse_codex_rate_limits(&value, checked_at);
                    got_limits = true;
                }
                Some(3) => {
                    if let Some(default_model) = parse_codex_default_model(&value) {
                        record_default_model(AgentCli::Codex, default_model);
                    }
                    got_models = true;
                }
                Some(4) => {
                    account_id = parse_codex_account_id(&value);
                    got_account = true;
                }
                _ => {}
            }
            if got_limits && got_models && got_account {
                break;
            }
        }
        let _ = child.kill().await;
        if let Some(ref mut l) = limits {
            l.account_id = account_id;
        }
        limits
    };
    tokio::time::timeout(PROBE_TIMEOUT, run)
        .await
        .ok()
        .flatten()
}

pub(crate) fn parse_codex_default_model(rpc_response: &Value) -> Option<String> {
    let list = rpc_response
        .get("result")
        .and_then(|r| r.get("data").or_else(|| r.get("models")))
        .and_then(Value::as_array)?;
    list.iter()
        .find(|m| m.get("isDefault").and_then(Value::as_bool) == Some(true))
        .and_then(|m| {
            m.get("model")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_claude_default_model(control_response: &Value) -> Option<String> {
    let list = control_response
        .get("response")
        .and_then(|r| r.get("response"))
        .and_then(|r| r.get("models"))
        .and_then(Value::as_array)?;
    list.iter()
        .find(|m| m.get("value").and_then(Value::as_str) == Some("default"))
        .and_then(|m| m.get("resolvedModel").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_codex_account_id(rpc_response: &Value) -> Option<String> {
    let account = rpc_response.get("result")?.get("account")?;
    let email = account.get("email").and_then(Value::as_str)?;
    let workspace = account
        .get("workspaceId")
        .or_else(|| account.get("accountId"))
        .and_then(Value::as_str);
    account_fingerprint(AgentCli::Codex, email, workspace)
}

pub(crate) fn parse_claude_account_id(control_response: &Value) -> Option<String> {
    let account = control_response
        .get("response")
        .and_then(|r| r.get("response"))
        .and_then(|r| r.get("account"))?;
    let email = account.get("email").and_then(Value::as_str)?;
    let workspace = account
        .get("organizationUuid")
        .or_else(|| account.get("organizationId"))
        .or_else(|| account.get("organization"))
        .and_then(Value::as_str);
    account_fingerprint(AgentCli::Claude, email, workspace)
}

pub(crate) fn parse_codex_rate_limits(
    rpc_response: &Value,
    checked_at: i64,
) -> Option<ProviderPlanLimits> {
    let result = rpc_response.get("result")?;
    let snapshot = result
        .get("rateLimitsByLimitId")
        .and_then(|m| m.get("codex"))
        .filter(|v| v.is_object())
        .or_else(|| result.get("rateLimits").filter(|v| v.is_object()))?;
    if let Some(limit_id) = snapshot.get("limitId").and_then(Value::as_str)
        && limit_id != "codex"
    {
        return None;
    }
    let plan_type = snapshot
        .get("planType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let is_monthly_plan = matches!(plan_type.as_deref(), Some("free" | "go"));
    let mut windows = Vec::new();
    for (id, fallback_mins) in [
        (
            "primary",
            if is_monthly_plan {
                MONTH_MINS
            } else {
                SESSION_MINS
            },
        ),
        ("secondary", WEEK_MINS),
    ] {
        let Some(win) = snapshot.get(id).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = win.get("usedPercent").and_then(Value::as_f64) else {
            continue;
        };
        if !used.is_finite() {
            continue;
        }
        let mins = win
            .get("windowDurationMins")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
            .unwrap_or(fallback_mins);
        let kind = kind_for_duration(mins);
        windows.push(PlanUsageWindow {
            id: id.to_string(),
            kind,
            label: label_for_kind(kind).to_string(),
            used_percent: clamp_percent(used),
            window_duration_mins: Some(mins),
            resets_at: parse_reset_epoch(win.get("resetsAt")),
        });
    }
    if let Some(ind) = snapshot.get("individualLimit").filter(|v| v.is_object())
        && let Some(remaining) = ind.get("remainingPercent").and_then(Value::as_f64)
        && remaining.is_finite()
    {
        windows.push(PlanUsageWindow {
            id: "individual".to_string(),
            kind: PlanWindowKind::Monthly,
            label: "Monthly credit limit".to_string(),
            used_percent: clamp_percent(100.0 - remaining),
            window_duration_mins: None,
            resets_at: parse_reset_epoch(ind.get("resetsAt")),
        });
    }
    if windows.is_empty() && plan_type.is_none() {
        return None;
    }
    Some(ProviderPlanLimits {
        provider: AgentCli::Codex,
        account_id: None,
        plan_type,
        checked_at,
        windows,
        error: None,
    })
}

async fn probe_claude(checked_at: i64) -> Option<ProviderPlanLimits> {
    let run = async {
        let mut child = Command::new(resolve_cli_bin(AgentCli::Claude))
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--setting-sources",
                "",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let init =
            r#"{"type":"control_request","request_id":"1","request":{"subtype":"initialize"}}"#;
        let usage =
            r#"{"type":"control_request","request_id":"2","request":{"subtype":"get_usage"}}"#;
        stdin.write_all(init.as_bytes()).await.ok()?;
        stdin.write_all(b"\n").await.ok()?;
        stdin.write_all(usage.as_bytes()).await.ok()?;
        stdin.write_all(b"\n").await.ok()?;
        let _ = stdin.flush().await;

        let mut lines = BufReader::new(stdout).lines();
        let mut account_id = None;
        for _ in 0..64 {
            let Some(line) = lines.next_line().await.ok()? else {
                break;
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) == Some("control_response") {
                match value
                    .get("response")
                    .and_then(|r| r.get("request_id"))
                    .and_then(Value::as_str)
                {
                    Some("1") => {
                        if let Some(default_model) = parse_claude_default_model(&value) {
                            record_default_model(AgentCli::Claude, default_model);
                        }
                        account_id = parse_claude_account_id(&value);
                    }
                    Some("2") => {
                        let _ = child.kill().await;
                        let mut limits = parse_claude_usage(&value, checked_at)?;
                        limits.account_id = account_id;
                        return Some(limits);
                    }
                    _ => {}
                }
            }
        }
        let _ = child.kill().await;
        None
    };
    tokio::time::timeout(PROBE_TIMEOUT, run)
        .await
        .ok()
        .flatten()
}

fn claude_window_percent(bucket: &Value) -> Option<f64> {
    if let Some(u) = bucket.get("utilization").and_then(Value::as_f64)
        && u.is_finite()
    {
        // Claude returns either 0..100 or 0..1 depending on CLI version; values > 1 are percentages.
        return Some(clamp_percent(if u > 0.0 && u <= 1.0 {
            u * 100.0
        } else {
            u
        }));
    }
    if let Some(u) = bucket.get("used_percent").and_then(Value::as_f64)
        && u.is_finite()
    {
        return Some(clamp_percent(u));
    }
    if let (Some(used), Some(limit)) = (
        bucket.get("used_credits").and_then(Value::as_f64),
        bucket.get("monthly_limit").and_then(Value::as_f64),
    ) && used.is_finite()
        && limit.is_finite()
        && limit > 0.0
    {
        return Some(clamp_percent((used / limit) * 100.0));
    }
    None
}

fn scope_token(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_sep = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn read_claude_spend_percent(rates: &Value) -> Option<(f64, Option<i64>)> {
    if let Some(spend) = rates.get("spend").filter(|v| v.is_object())
        && spend.get("enabled").and_then(Value::as_bool) == Some(true)
        && let (Some(used), Some(limit)) = (spend.get("used"), spend.get("limit"))
    {
        let used_cur = used
            .get("currency")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let limit_cur = limit
            .get("currency")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let used_exp = used.get("exponent").and_then(Value::as_u64);
        let limit_exp = limit.get("exponent").and_then(Value::as_u64);
        let used_amt = used.get("amount_minor").and_then(Value::as_f64);
        let limit_amt = limit.get("amount_minor").and_then(Value::as_f64);
        if !used_cur.is_empty()
            && used_cur == limit_cur
            && used_exp.is_some()
            && used_exp == limit_exp
            && let (Some(u), Some(l)) = (used_amt, limit_amt)
            && u.is_finite()
            && l.is_finite()
            && u >= 0.0
            && l > 0.0
        {
            return Some((
                clamp_percent((u / l) * 100.0),
                parse_reset_epoch(spend.get("resets_at")),
            ));
        }
    }
    if let Some(extra) = rates.get("extra_usage").filter(|v| v.is_object())
        && extra.get("is_enabled").and_then(Value::as_bool) == Some(true)
        && let Some(pct) = claude_window_percent(extra)
    {
        return Some((pct, parse_reset_epoch(extra.get("resets_at"))));
    }
    None
}

pub(crate) fn parse_claude_usage(
    control_response: &Value,
    checked_at: i64,
) -> Option<ProviderPlanLimits> {
    let resp = control_response.get("response")?;
    if resp.get("subtype").and_then(Value::as_str) != Some("success") {
        return None;
    }
    let body = resp.get("response")?;
    let plan_type = body
        .get("subscription_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let mut windows = Vec::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    if let Some(rates) = body.get("rate_limits").filter(|v| v.is_object()) {
        for (key, kind, label, mins) in [
            (
                "five_hour",
                PlanWindowKind::Session,
                "Session",
                SESSION_MINS,
            ),
            ("seven_day", PlanWindowKind::Weekly, "Weekly", WEEK_MINS),
        ] {
            let Some(bucket) = rates.get(key).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(used_percent) = claude_window_percent(bucket) else {
                continue;
            };
            seen_ids.insert(key.to_string());
            windows.push(PlanUsageWindow {
                id: key.to_string(),
                kind,
                label: label.to_string(),
                used_percent,
                window_duration_mins: Some(mins),
                resets_at: parse_reset_epoch(bucket.get("resets_at")),
            });
        }
        if let Some(scoped) = rates.get("model_scoped").and_then(Value::as_array) {
            for entry in scoped {
                let Some(display_name) = entry
                    .get("display_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(used_percent) = claude_window_percent(entry) else {
                    continue;
                };
                let token = scope_token(display_name);
                if token.is_empty() {
                    continue;
                }
                let id = format!("seven_day_{token}");
                if !seen_ids.insert(id.clone()) {
                    continue;
                }
                windows.push(PlanUsageWindow {
                    id: id.chars().take(128).collect(),
                    kind: PlanWindowKind::Weekly,
                    label: format!("Weekly · {display_name}")
                        .chars()
                        .take(128)
                        .collect(),
                    used_percent,
                    window_duration_mins: Some(WEEK_MINS),
                    resets_at: parse_reset_epoch(entry.get("resets_at")),
                });
            }
        }
        // Fallback for older Claude CLIs that emit fixed seven_day_opus / seven_day_sonnet keys.
        for (key, label) in [
            ("seven_day_opus", "Weekly · Opus"),
            ("seven_day_sonnet", "Weekly · Sonnet"),
        ] {
            if seen_ids.contains(key) {
                continue;
            }
            let Some(bucket) = rates.get(key).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(used_percent) = claude_window_percent(bucket) else {
                continue;
            };
            seen_ids.insert(key.to_string());
            windows.push(PlanUsageWindow {
                id: key.to_string(),
                kind: PlanWindowKind::Weekly,
                label: label.to_string(),
                used_percent,
                window_duration_mins: Some(WEEK_MINS),
                resets_at: parse_reset_epoch(bucket.get("resets_at")),
            });
        }
        if let Some((used_percent, resets_at)) = read_claude_spend_percent(rates) {
            windows.push(PlanUsageWindow {
                id: "monthly_spend".to_string(),
                kind: PlanWindowKind::Monthly,
                label: "Monthly spend".to_string(),
                used_percent,
                window_duration_mins: Some(MONTH_MINS),
                resets_at,
            });
        }
    }
    if windows.is_empty() && plan_type.is_none() {
        return None;
    }
    Some(ProviderPlanLimits {
        provider: AgentCli::Claude,
        account_id: None,
        plan_type,
        checked_at,
        windows,
        error: None,
    })
}

fn read_antigravity_account_id() -> Option<String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let path = PathBuf::from(home)
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let email = val.get("id_token_email").and_then(Value::as_str)?;
    account_fingerprint(AgentCli::Antigravity, email, None)
}

async fn probe_antigravity(checked_at: i64) -> Option<ProviderPlanLimits> {
    let run = async {
        let output = Command::new(resolve_cli_bin(AgentCli::Antigravity))
            .args(["usage", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .ok()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut limits = parse_antigravity_usage(&stdout, checked_at)?;
        limits.account_id = read_antigravity_account_id();
        Some(limits)
    };
    tokio::time::timeout(PROBE_TIMEOUT, run)
        .await
        .ok()
        .flatten()
}

pub(crate) fn parse_antigravity_usage(stdout: &str, checked_at: i64) -> Option<ProviderPlanLimits> {
    let value: Value = serde_json::from_str(stdout.trim()).ok()?;
    if value.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return None;
    }
    let groups = value
        .get("command")?
        .get("data")?
        .get("groups")?
        .as_array()?;
    let mut windows = Vec::new();
    for group in groups {
        let group_name = group
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Antigravity");
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        for bucket in buckets {
            let Some(id) = bucket
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(remaining) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            if !remaining.is_finite() {
                continue;
            }
            let (kind, suffix, mins) = match bucket.get("window").and_then(Value::as_str) {
                Some("5h") => (PlanWindowKind::Session, "5-hour", Some(SESSION_MINS)),
                Some("weekly") => (PlanWindowKind::Weekly, "Weekly", Some(WEEK_MINS)),
                _ => (
                    PlanWindowKind::Other,
                    bucket
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Quota"),
                    None,
                ),
            };
            let label: String = format!("{group_name} · {suffix}")
                .chars()
                .take(128)
                .collect();
            windows.push(PlanUsageWindow {
                id: id.chars().take(128).collect(),
                kind,
                label,
                used_percent: clamp_percent((1.0 - remaining) * 100.0),
                window_duration_mins: mins,
                resets_at: parse_reset_epoch(bucket.get("reset_time")),
            });
        }
    }
    if windows.is_empty() {
        return None;
    }
    // Sort 5h session windows before weekly windows within each group.
    windows.sort_by_key(|w| match w.kind {
        PlanWindowKind::Session => 0,
        PlanWindowKind::Weekly => 1,
        PlanWindowKind::Monthly => 2,
        PlanWindowKind::Other => 3,
    });
    Some(ProviderPlanLimits {
        provider: AgentCli::Antigravity,
        account_id: None,
        plan_type: None,
        checked_at,
        windows,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_codex_rate_limits_snapshot() {
        let resp = json!({
            "id": 2,
            "result": {
                "rateLimits": {
                    "limitId": "codex",
                    "planType": "prolite",
                    "primary": { "usedPercent": 26, "windowDurationMins": 10080, "resetsAt": 1796888292 },
                    "secondary": null
                }
            }
        });
        let parsed = parse_codex_rate_limits(&resp, 1_796_676_637).expect("codex limits");
        assert_eq!(parsed.provider, AgentCli::Codex);
        assert_eq!(parsed.plan_type.as_deref(), Some("prolite"));
        assert_eq!(parsed.windows.len(), 1);
        assert_eq!(parsed.windows[0].kind, PlanWindowKind::Weekly);
        assert_eq!(parsed.windows[0].label, "Weekly");
        assert!((parsed.windows[0].used_percent - 26.0).abs() < 0.01);
        assert_eq!(parsed.windows[0].resets_at, Some(1_796_888_292));
    }

    #[test]
    fn parses_claude_get_usage_with_extra_usage_and_windows() {
        let resp = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "2",
                "response": {
                    "subscription_type": "enterprise",
                    "rate_limits": {
                        "five_hour": { "utilization": 42.5, "resets_at": "2026-12-08T05:00:00Z" },
                        "seven_day": null,
                        "extra_usage": { "is_enabled": true, "monthly_limit": 5000, "used_credits": 5015 }
                    }
                }
            }
        });
        let parsed = parse_claude_usage(&resp, 1_796_676_637).expect("claude limits");
        assert_eq!(parsed.provider, AgentCli::Claude);
        assert_eq!(parsed.plan_type.as_deref(), Some("enterprise"));
        assert_eq!(parsed.windows.len(), 2);
        assert_eq!(parsed.windows[0].label, "Session");
        assert!((parsed.windows[0].used_percent - 42.5).abs() < 0.01);
        assert_eq!(parsed.windows[1].label, "Monthly spend");
        assert!((parsed.windows[1].used_percent - 100.0).abs() < 0.01);
    }

    #[test]
    fn parses_codex_rate_limits_by_limit_id_and_account_fingerprint() {
        let resp = json!({
            "id": 2,
            "result": {
                "rateLimits": {
                    "limitId": "other_model",
                    "primary": { "usedPercent": 99, "windowDurationMins": 300 }
                },
                "rateLimitsByLimitId": {
                    "codex": {
                        "limitId": "codex",
                        "planType": "plus",
                        "primary": { "usedPercent": 15, "windowDurationMins": 300, "resetsAt": 1796888292 }
                    }
                }
            }
        });
        let parsed = parse_codex_rate_limits(&resp, 1_796_676_637).expect("codex limits");
        assert_eq!(parsed.plan_type.as_deref(), Some("plus"));
        assert_eq!(parsed.windows.len(), 1);
        assert!((parsed.windows[0].used_percent - 15.0).abs() < 0.01);

        let acct1 = parse_codex_account_id(&json!({
            "id": 4,
            "result": { "account": { "email": "User@Example.com ", "workspaceId": "ws-1" } }
        }));
        let acct2 = parse_codex_account_id(&json!({
            "id": 4,
            "result": { "account": { "email": "user@example.com", "workspaceId": "WS-1" } }
        }));
        assert!(acct1.as_deref().is_some_and(|s| s.starts_with("acct_")));
        assert_eq!(acct1, acct2);
    }

    #[test]
    fn parses_claude_model_scoped_and_prefers_spend_over_extra() {
        let resp = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "2",
                "response": {
                    "subscription_type": "max",
                    "rate_limits": {
                        "five_hour": { "utilization": 12.0, "resets_at": "2026-12-08T05:00:00Z" },
                        "model_scoped": [
                            { "display_name": "Sonnet", "utilization": 33.5, "resets_at": "2026-12-13T00:00:00Z" }
                        ],
                        "seven_day_sonnet": { "utilization": 99.0 },
                        "spend": {
                            "enabled": true,
                            "used": { "amount_minor": 2500, "currency": "USD", "exponent": 2 },
                            "limit": { "amount_minor": 10000, "currency": "USD", "exponent": 2 }
                        },
                        "extra_usage": { "is_enabled": true, "monthly_limit": 5000, "used_credits": 5000 }
                    }
                }
            }
        });
        let parsed = parse_claude_usage(&resp, 1_796_676_637).expect("claude limits");
        assert_eq!(parsed.windows.len(), 3);
        assert_eq!(parsed.windows[1].id, "seven_day_sonnet");
        assert_eq!(parsed.windows[1].label, "Weekly · Sonnet");
        assert!((parsed.windows[1].used_percent - 33.5).abs() < 0.01);
        assert_eq!(parsed.windows[2].id, "monthly_spend");
        assert!((parsed.windows[2].used_percent - 25.0).abs() < 0.01);
    }

    #[test]
    fn parses_antigravity_usage_json_and_ignores_epoch_reset() {
        let raw = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.875, "reset_time": "2026-12-13T08:39:45Z"},
                                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z"}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let parsed = parse_antigravity_usage(raw, 1_796_676_637).expect("agy limits");
        assert_eq!(parsed.provider, AgentCli::Antigravity);
        assert_eq!(parsed.windows.len(), 2);
        assert_eq!(parsed.windows[0].id, "gemini-5h");
        assert_eq!(parsed.windows[0].label, "Gemini Models · 5-hour");
        assert_eq!(parsed.windows[0].resets_at, None);
        assert_eq!(parsed.windows[1].id, "gemini-weekly");
        assert!((parsed.windows[1].used_percent - 12.5).abs() < 0.01);
        assert!(parsed.windows[1].resets_at.is_some());
    }

    #[test]
    fn parses_default_models_from_codex_and_claude_probes() {
        let codex = json!({
            "id": 3,
            "result": {
                "data": [
                    { "id": "gpt-6.2-sol", "model": "gpt-6.2-sol", "isDefault": true },
                    { "id": "gpt-6.1-sol", "model": "gpt-6.1-sol", "isDefault": false }
                ]
            }
        });
        assert_eq!(
            parse_codex_default_model(&codex).as_deref(),
            Some("gpt-6.2-sol")
        );

        let claude = json!({
            "type": "control_response",
            "response": {
                "request_id": "1",
                "response": {
                    "models": [
                        { "value": "default", "resolvedModel": "claude-sonnet-5-5" },
                        { "value": "opus", "resolvedModel": "claude-opus-5-5" }
                    ]
                }
            }
        });
        assert_eq!(
            parse_claude_default_model(&claude).as_deref(),
            Some("claude-sonnet-5-5")
        );
    }
}

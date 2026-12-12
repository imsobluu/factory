//! Shared quota window normalization for managed sessions and coordinator polling.
//! Window mapping adapted from pingdotgg/t3code (MIT License).
use crate::{AgentCli, PlanUsageWindow, PlanWindowKind, ProviderPlanLimits};
use serde_json::Value;

const SESSION_MINS: u32 = 5 * 60;
const WEEK_MINS: u32 = 7 * 24 * 60;
const MONTH_MINS: u32 = 30 * 24 * 60;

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

/// Only consider the provider's structured token-count events from the current
/// isolated CLI turn. A model's answer can contain arbitrary JSON examples.
pub fn codex_rollout_limits(content: &str, checked_at: i64) -> Option<ProviderPlanLimits> {
    content
        .lines()
        .rev()
        .filter(|line| line.contains("rate_limits"))
        .find_map(|line| {
            let event: Value = serde_json::from_str(line).ok()?;
            if event["type"] != "event_msg" || event["payload"]["type"] != "token_count" {
                return None;
            }
            parse_codex_snapshot(event["payload"].get("rate_limits")?, checked_at)
                .filter(|p| !p.windows.is_empty())
        })
}

pub fn parse_codex_rate_limits(
    rpc_response: &Value,
    checked_at: i64,
) -> Option<ProviderPlanLimits> {
    let result = rpc_response.get("result")?;
    let snapshot = result
        .get("rateLimitsByLimitId")
        .and_then(|m| m.get("codex"))
        .filter(|v| v.is_object())
        .or_else(|| result.get("rateLimits").filter(|v| v.is_object()))?;
    parse_codex_snapshot(snapshot, checked_at)
}

pub fn parse_codex_snapshot(snapshot: &Value, checked_at: i64) -> Option<ProviderPlanLimits> {
    if let Some(limit_id) = snapshot
        .get("limitId")
        .or_else(|| snapshot.get("limit_id"))
        .and_then(Value::as_str)
        && limit_id != "codex"
    {
        return None;
    }
    let plan_type = snapshot
        .get("planType")
        .or_else(|| snapshot.get("plan_type"))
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
        let Some(win) = snapshot
            .get(id)
            .or_else(|| snapshot.get(format!("{id}_window")))
            .filter(|v| v.is_object())
        else {
            continue;
        };
        let Some(used) = win
            .get("usedPercent")
            .or_else(|| win.get("used_percent"))
            .and_then(Value::as_f64)
        else {
            continue;
        };
        if !used.is_finite() {
            continue;
        }
        let mins = win
            .get("windowDurationMins")
            .or_else(|| win.get("window_minutes"))
            .and_then(Value::as_u64)
            .or_else(|| win.get("limit_window_seconds")?.as_u64().map(|v| v / 60))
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
            resets_at: parse_reset_epoch(
                win.get("resetsAt")
                    .or_else(|| win.get("resets_at"))
                    .or_else(|| win.get("reset_at")),
            ),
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
        instance_id: None,
        plan_type,
        checked_at,
        windows,
        monthly_zero_cap: false,
        reset_credits: None,
        error: None,
    })
}

fn claude_window_percent(bucket: &Value, rpc: bool) -> Option<f64> {
    if let Some(u) = bucket.get("utilization").and_then(Value::as_f64)
        && u.is_finite()
    {
        // Claude returns either 0..100 or 0..1 depending on CLI version; values > 1 are percentages.
        return Some(clamp_percent(if rpc && u > 0.0 && u <= 1.0 {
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

fn read_claude_spend_percent(rates: &Value, rpc: bool) -> Option<(f64, Option<i64>)> {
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
        && extra["monthly_limit"].as_f64() != Some(0.0)
        && let Some(pct) = claude_window_percent(extra, rpc)
    {
        return Some((pct, parse_reset_epoch(extra.get("resets_at"))));
    }
    None
}

pub fn parse_claude_usage(control_response: &Value, checked_at: i64) -> Option<ProviderPlanLimits> {
    let resp = control_response.get("response")?;
    if resp.get("subtype").and_then(Value::as_str) != Some("success") {
        return None;
    }
    let body = resp.get("response")?;
    parse_claude_limits(
        body.get("rate_limits")?,
        body.get("subscription_type"),
        checked_at,
        true,
    )
}

/// The HTTP usage API reports percentages. Some RPC versions report fractions.
pub fn parse_claude_limits(
    rates: &Value,
    subscription: Option<&Value>,
    checked_at: i64,
    rpc: bool,
) -> Option<ProviderPlanLimits> {
    let plan_type = subscription
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let mut windows = Vec::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    if rates.is_object() {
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
            let Some(used_percent) = claude_window_percent(bucket, rpc) else {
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
                let Some(used_percent) = claude_window_percent(entry, rpc) else {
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
            let Some(used_percent) = claude_window_percent(bucket, rpc) else {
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
        if let Some((used_percent, resets_at)) = read_claude_spend_percent(rates, rpc) {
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
        instance_id: None,
        plan_type,
        checked_at,
        windows,
        monthly_zero_cap: rates["extra_usage"]["is_enabled"] == true
            && rates["extra_usage"]["monthly_limit"].as_f64() == Some(0.0),
        reset_credits: None,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn managed_codex_rollout_uses_only_latest_token_count_quota() {
        let content = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":10}}}}
{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"plan_type":"plus","primary":{"used_percent":35,"window_minutes":300,"resets_at":456}}}}
{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"unrelated","primary":{"used_percent":99}}}}
{"type":"response_item","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":65}}}}"#;
        let plan = codex_rollout_limits(content, 123).unwrap();
        assert_eq!(plan.checked_at, 123);
        assert_eq!(plan.plan_type.as_deref(), Some("plus"));
        assert_eq!(plan.windows[0].used_percent, 35.);
        assert_eq!(plan.windows[0].resets_at, Some(456));
    }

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
    fn claude_zero_spend_cap_is_explicit_and_has_no_percentage() {
        for (extra, expected) in [
            (
                json!({"is_enabled":true, "monthly_limit":0, "utilization":0}),
                true,
            ),
            (json!({"is_enabled":true, "monthly_limit":0.0}), true),
            (json!({"is_enabled":false, "monthly_limit":0}), false),
            (json!({"monthly_limit":0}), false),
            (json!({"is_enabled":true, "monthly_limit":"0"}), false),
            (json!({"is_enabled":true, "monthly_limit":100}), false),
            (json!({"is_enabled":true}), false),
            (json!(null), false),
        ] {
            let rates = json!({"extra_usage":extra, "five_hour":{"utilization":42}});
            let plan = parse_claude_limits(&rates, None, 1_796_676_637, false).unwrap();
            assert_eq!(plan.monthly_zero_cap, expected, "{extra}");
            assert_eq!(plan.windows.len(), 1);
            assert_eq!(plan.windows[0].used_percent, 42.0);
            let wire = serde_json::to_value(&plan).unwrap();
            assert_eq!(
                wire.get("monthly_zero_cap"),
                expected.then_some(&Value::Bool(true))
            );
            assert_eq!(
                serde_json::from_value::<ProviderPlanLimits>(wire).unwrap(),
                plan
            );
        }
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
    fn parses_codex_rate_limits_by_limit_id() {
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
}

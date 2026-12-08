//! Structured usage reported by agent CLI processes.
use crate::AgentCli;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Default)]
pub struct CliTelemetry {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub speed: Option<String>,
    pub usage: Option<CliTokenUsage>,
    pub transcript: Option<(&'static str, String)>,
}

impl CliTelemetry {
    pub fn fill_settings(&mut self, model: Option<&str>, effort: Option<&str>) {
        if self.model.is_none() {
            self.model = model.and_then(setting).map(str::to_owned);
        }
        if self.effort.is_none() {
            self.effort = effort.and_then(setting).map(str::to_owned);
        }
    }
}

pub fn provider_quota_error(error: &Value) -> bool {
    ["code", "type"].into_iter().any(|field| {
        matches!(
            error[field].as_str(),
            Some(
                "rate_limit_error"
                    | "rate_limit_exceeded"
                    | "insufficient_quota"
                    | "usage_limit_reached"
                    | "usage_limit_exceeded"
            )
        )
    }) || error["status"].as_u64() == Some(429)
        || error["message"].as_str().is_some_and(|message| {
            message
                .to_ascii_lowercase()
                .starts_with("your credit balance is too low")
        })
}

pub fn cli_quota_error(cli: AgentCli, stdout: &str, stderr: &str) -> bool {
    fn quota_message(message: &str) -> bool {
        let message = message.trim().to_ascii_lowercase();
        let message = message.strip_prefix("error: ").unwrap_or(&message);
        message.starts_with("you've hit your usage limit")
            || message.starts_with("you've reached your usage limit")
            || message.starts_with("you've hit your limit")
            || message.starts_with("you've hit your individual spend limit")
            || message.starts_with("you've hit your spend limit")
            || message.starts_with("rate limit reached")
            || message.starts_with("rate limit exceeded")
            || message.starts_with("quota exceeded")
            || message.starts_with("insufficient quota")
            || message.starts_with("unexpected status 429")
            || message.starts_with("api error: 429")
            || message.starts_with("credit balance is too low")
            || message.starts_with("your credit balance is too low")
    }
    let error =
        |e: &Value| provider_quota_error(e) || e["message"].as_str().is_some_and(quota_message);
    let structured = match cli {
        AgentCli::Codex => stdout
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|event| match event["type"].as_str() {
                Some("error" | "turn.failed") => error(&event) || error(&event["error"]),
                _ => false,
            }),
        AgentCli::Claude => serde_json::from_str::<Value>(stdout).is_ok_and(|event| {
            let api_quota = event["api_error_status"].as_u64() == Some(429)
                || matches!(
                    event["api_error_type"].as_str(),
                    Some("rate_limit_error" | "rate_limit_exceeded")
                )
                || matches!(
                    event["api_error"].as_str(),
                    Some(
                        "usage_limit_reached"
                            | "usage_limit_exceeded"
                            | "rate_limit_exceeded"
                            | "insufficient_quota"
                    )
                );
            event["is_error"].as_bool() == Some(true)
                && (api_quota
                    || error(&event["error"])
                    || event["result"].as_str().is_some_and(quota_message))
        }),
        AgentCli::Antigravity => {
            serde_json::from_str::<AntigravityEnvelope>(stdout).is_ok_and(|event| {
                !event.is_success() && event.error.as_deref().is_some_and(quota_message)
            })
        }
    };
    structured || stderr.lines().any(quota_message)
}

#[test]
fn quota_detection_ignores_agent_text_and_other_cli_failures() {
    assert!(cli_quota_error(
        AgentCli::Codex,
        r#"{"type":"turn.failed","error":{"code":"usage_limit_reached"}}"#,
        ""
    ));
    assert!(cli_quota_error(
        AgentCli::Claude,
        r#"{"type":"result","is_error":true,"result":"You've hit your limit · resets later"}"#,
        ""
    ));
    assert!(cli_quota_error(
        AgentCli::Claude,
        r#"{"type":"result","is_error":true,"api_error_status":429,"api_error_type":"rate_limit_error","api_error":"usage_limit_reached","result":"You've hit your individual spend limit · run /usage-credits"}"#,
        ""
    ));
    assert!(cli_quota_error(
        AgentCli::Codex,
        "",
        "Error: unexpected status 429 Too Many Requests"
    ));
    assert!(!cli_quota_error(
        AgentCli::Codex,
        r#"{"type":"item.completed","item":{"text":"Rate limit exceeded."}}"#,
        "exit due to auth failure"
    ));
    assert!(!cli_quota_error(
        AgentCli::Claude,
        r#"{"is_error":false,"result":"Rate limit exceeded."}"#,
        "API Error: 402 run budget exhausted"
    ));
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Deserialize)]
pub struct CliTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(skip)]
    pub cache_creation_input_tokens: u64,
    #[serde(skip)]
    pub cache_creation_1h_input_tokens: u64,
    #[serde(skip)]
    pub cache_creation_12h_input_tokens: u64,
    #[serde(skip)]
    pub total_cost_usd: Option<f64>,
}

impl CliTokenUsage {
    /// OpenAI includes cache writes in its input total.
    pub fn set_openai_cache_writes(&mut self, details: &Value) {
        if let Some(writes) = details["cache_write_tokens"].as_u64() {
            self.cache_creation_input_tokens = writes;
            self.cache_creation_12h_input_tokens =
                details["cache_write_tokens_details"]["ttl_12h_tokens"]
                    .as_u64()
                    .unwrap_or(0);
        }
    }

    /// Claude reports uncached input, cache writes and cache reads separately.
    pub fn add_claude_cache(&mut self, value: &Value) -> Option<()> {
        let n = |field: &str| {
            value
                .get(field)
                .filter(|value| !value.is_null())
                .map_or(Some(0), Value::as_u64)
        };
        let reads = n("cache_read_input_tokens")?;
        let writes = n("cache_creation_input_tokens")?;
        let hour = value["cache_creation"]
            .get("ephemeral_1h_input_tokens")
            .filter(|value| !value.is_null())
            .map_or(Some(0), Value::as_u64)?;
        self.input_tokens = self.input_tokens.checked_add(reads)?.checked_add(writes)?;
        self.cached_input_tokens = self.cached_input_tokens.checked_add(reads)?;
        if writes > 0 {
            self.cache_creation_input_tokens = writes;
            self.cache_creation_1h_input_tokens = hour.min(writes);
        }
        Some(())
    }
}

fn setting(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then_some(value)
}

fn model(value: &Value) -> Option<String> {
    value.as_str().and_then(setting).map(str::to_owned)
}

pub fn cli_reasoning_effort(value: &Value) -> Option<String> {
    [
        &value["reasoning"]["effort"],
        &value["output_config"]["effort"],
        &value["reasoning_effort"],
        &value["model_reasoning_effort"],
        &value["effortLevel"],
        &value["effort"],
    ]
    .into_iter()
    .find_map(model)
}

pub fn codex_config_telemetry(contents: &str) -> CliTelemetry {
    let Ok(config) = toml::from_str::<toml::Table>(contents) else {
        return CliTelemetry::default();
    };
    let profile = config
        .get("profile")
        .and_then(toml::Value::as_str)
        .and_then(|name| config.get("profiles")?.get(name)?.as_table());
    let mut telemetry = CliTelemetry::default();
    for table in profile.into_iter().chain([&config]) {
        telemetry.fill_settings(
            table.get("model").and_then(toml::Value::as_str),
            table
                .get("model_reasoning_effort")
                .and_then(toml::Value::as_str),
        );
    }
    telemetry
}

fn tokens(value: &Value) -> Option<CliTokenUsage> {
    let mut usage: CliTokenUsage = serde_json::from_value(value.clone()).ok()?;
    if let Some(cached) = value
        .get("input_tokens_details")
        .and_then(|v| v.get("cached_tokens"))
    {
        usage.cached_input_tokens = cached.as_u64()?;
    }
    usage.set_openai_cache_writes(&value["input_tokens_details"]);
    (usage.cached_input_tokens <= usage.input_tokens).then_some(usage)
}

pub fn codex_cli_telemetry(stdout: &str, stderr: &str) -> CliTelemetry {
    let mut telemetry = CliTelemetry::default();
    let mut response_usage = None;
    for event in stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        match event["type"].as_str() {
            Some("thread.started" | "turn.started" | "turn.completed" | "response.completed") => {
                if let Some(name) =
                    model(&event["response"]["model"]).or_else(|| model(&event["model"]))
                {
                    telemetry.model = Some(name);
                }
                if let Some(effort) = cli_reasoning_effort(&event["response"])
                    .or_else(|| cli_reasoning_effort(&event))
                {
                    telemetry.effort = Some(effort);
                }
            }
            _ => continue,
        }
        match event["type"].as_str() {
            Some("turn.completed") => telemetry.usage = tokens(&event["usage"]),
            Some("response.completed") => {
                response_usage =
                    tokens(&event["response"]["usage"]).or_else(|| tokens(&event["usage"]));
            }
            _ => {}
        }
    }
    telemetry.usage = telemetry.usage.or(response_usage);
    if telemetry.usage.is_none() || telemetry.model.is_none() || telemetry.effort.is_none() {
        let legacy = cli_stderr_telemetry(stderr);
        telemetry.fill_settings(legacy.model.as_deref(), legacy.effort.as_deref());
        telemetry.usage = telemetry.usage.or(legacy.usage);
    }
    if telemetry.model.is_none() || telemetry.effort.is_none() {
        for line in stderr
            .lines()
            .skip_while(|line| !line.starts_with("OpenAI Codex "))
            .skip_while(|line| *line != "--------")
            .skip(1)
            .take_while(|line| *line != "--------")
        {
            telemetry.fill_settings(
                line.strip_prefix("model: "),
                line.strip_prefix("reasoning effort: "),
            );
        }
    }
    telemetry
}

/// Older CLI integrations emitted a standalone usage summary on stderr.
pub fn cli_stderr_telemetry(stderr: &str) -> CliTelemetry {
    stderr
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|value| claude_cli_telemetry(&value))
        .find(|telemetry| telemetry.usage.is_some())
        .unwrap_or_default()
}

fn reported_cost(value: Option<&Value>) -> Option<f64> {
    value?
        .as_f64()
        .filter(|cost| cost.is_finite() && *cost >= 0.)
}

pub fn claude_cli_telemetry(envelope: &Value) -> CliTelemetry {
    let model_usage = envelope["modelUsage"].as_object();
    let model = model(&envelope["model"]).or_else(|| {
        model_usage?
            .iter()
            .filter_map(|(name, usage)| Some((setting(name)?, &usage["outputTokens"])))
            .max_by_key(|(_, count)| count.as_u64().unwrap_or_default())
            .map(|(name, _)| name)
            .map(str::to_owned)
    });
    let usage = tokens(&envelope["usage"]).and_then(|mut usage| {
        usage.add_claude_cache(&envelope["usage"])?;
        usage.total_cost_usd = reported_cost(envelope.get("total_cost_usd"));
        // A malformed reported cost must not look like a valid CLI charge.
        (envelope.get("total_cost_usd").is_none() || usage.total_cost_usd.is_some())
            .then_some(usage)
    });
    CliTelemetry {
        model,
        effort: cli_reasoning_effort(envelope),
        speed: envelope["speed"]
            .as_str()
            .or_else(|| envelope["service_tier"].as_str())
            .and_then(setting)
            .map(str::to_owned),
        usage,
        transcript: None,
    }
}

/// Extract model, reasoning effort, and cumulative token usage from a Codex rollout session
/// transcript (`sessions/.../rollout-*.jsonl`).
pub fn codex_rollout_telemetry(jsonl: &str) -> CliTelemetry {
    let mut telemetry = CliTelemetry::default();
    for event in jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        match event["type"].as_str() {
            Some("turn_context") => {
                let payload = &event["payload"];
                if let Some(name) = model(&payload["model"]) {
                    telemetry.model = Some(name);
                }
                if let Some(effort) = cli_reasoning_effort(payload) {
                    telemetry.effort = Some(effort);
                }
                if let Some(tier) = payload["service_tier"]
                    .as_str()
                    .or_else(|| payload["speed"].as_str())
                    .and_then(setting)
                {
                    telemetry.speed = Some(tier.to_owned());
                }
            }
            Some("event_msg") if event["payload"]["type"].as_str() == Some("token_count") => {
                let info = &event["payload"]["info"];
                if let Some(usage) = tokens(&info["total_token_usage"]) {
                    telemetry.usage = Some(usage);
                }
            }
            _ => {}
        }
    }
    telemetry
}

/// Scan a stored per-turn CLI transcript (Codex rollout/JSONL, Claude JSON/JSONL, or Antigravity
/// JSON envelope) and extract resolved model, reasoning effort, and token usage.
pub fn scan_turn_transcript(cli: AgentCli, content: &str) -> CliTelemetry {
    let mut telemetry = match cli {
        AgentCli::Codex => {
            let mut telemetry = codex_rollout_telemetry(content);
            let stream = codex_cli_telemetry(content, "");
            telemetry.fill_settings(stream.model.as_deref(), stream.effort.as_deref());
            telemetry.usage = telemetry.usage.or(stream.usage);
            telemetry
        }
        AgentCli::Claude => {
            if let Ok(value) = serde_json::from_str::<Value>(content) {
                claude_cli_telemetry(&value)
            } else {
                let mut telemetry = CliTelemetry::default();
                for event in content
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                {
                    if event["type"].as_str() == Some("result") {
                        let parsed = claude_cli_telemetry(&event);
                        telemetry.fill_settings(parsed.model.as_deref(), parsed.effort.as_deref());
                        telemetry.usage = telemetry.usage.or(parsed.usage);
                    } else if event["type"].as_str() == Some("assistant") {
                        let msg = &event["message"];
                        if let Some(name) = model(&msg["model"]).filter(|m| m != "<synthetic>") {
                            telemetry.model = Some(name);
                        }
                    }
                }
                telemetry
            }
        }
        AgentCli::Antigravity => serde_json::from_str::<AntigravityEnvelope>(content)
            .map(|envelope| envelope.telemetry())
            .unwrap_or_default(),
    };
    if telemetry
        .model
        .as_deref()
        .is_some_and(|m| m.trim().is_empty() || m.eq_ignore_ascii_case("unknown"))
    {
        telemetry.model = None;
    }
    telemetry
}

/// Extract configured default model and effort from Antigravity settings/config JSON.
pub fn antigravity_settings_telemetry(value: &Value) -> CliTelemetry {
    let user_settings = &value["userSettings"];
    let mut telemetry = CliTelemetry::default();
    telemetry.fill_settings(
        model(&value["model"])
            .or_else(|| model(&user_settings["model"]))
            .or_else(|| model(&value["defaultModel"]))
            .as_deref(),
        cli_reasoning_effort(value)
            .or_else(|| cli_reasoning_effort(user_settings))
            .as_deref(),
    );
    telemetry
}

#[derive(Debug, Deserialize)]
pub struct AntigravityEnvelope {
    status: String,
    pub response: String,
    pub error: Option<String>,
    pub structured_output: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    usage: Option<AntigravityUsage>,
}

#[derive(Debug, Deserialize)]
struct AntigravityUsage {
    input_tokens: u64,
    output_tokens: u64,
    thinking_tokens: u64,
    cache_read_tokens: u64,
    total_tokens: u64,
}

impl AntigravityEnvelope {
    pub fn is_success(&self) -> bool {
        self.status == "SUCCESS" && self.error.is_none()
    }

    pub fn telemetry(&self) -> CliTelemetry {
        let usage = self.usage.as_ref().and_then(|usage| {
            // The CLI includes thinking in output, while cache_read_tokens is reported
            // separately from non-cached input_tokens (with total_tokens = input + output).
            let total_input = usage.input_tokens.checked_add(usage.cache_read_tokens)?;
            (usage.thinking_tokens <= usage.output_tokens
                && usage.input_tokens.checked_add(usage.output_tokens) == Some(usage.total_tokens))
            .then_some(CliTokenUsage {
                input_tokens: total_input,
                output_tokens: usage.output_tokens,
                cached_input_tokens: usage.cache_read_tokens,
                ..Default::default()
            })
        });
        let mut telemetry = CliTelemetry {
            usage,
            ..Default::default()
        };
        telemetry.fill_settings(self.model.as_deref(), self.effort.as_deref());
        telemetry
    }

    pub fn has_valid_usage(&self) -> bool {
        self.usage.is_none() || self.telemetry().usage.is_some()
    }
}

#[test]
fn antigravity_envelope_validates_usage_and_terminal_status() {
    let raw = r#"{"status":"SUCCESS","response":"done","usage":{"input_tokens":10415,"output_tokens":657,"thinking_tokens":616,"cache_read_tokens":8113,"total_tokens":11072}}"#;
    let envelope: AntigravityEnvelope = serde_json::from_str(raw).unwrap();
    assert!(envelope.is_success());
    assert_eq!(envelope.response, "done");
    let usage = envelope.telemetry().usage.unwrap();
    assert_eq!(usage.input_tokens, 10415 + 8113);
    assert_eq!(usage.cached_input_tokens, 8113);
    assert_eq!(usage.output_tokens, 657);
    // Multi-turn cached runs commonly have cache_read_tokens >> non-cached input_tokens.
    let cached = r#"{"status":"SUCCESS","response":"done","usage":{"input_tokens":152657,"output_tokens":4200,"thinking_tokens":1800,"cache_read_tokens":1075965,"total_tokens":156857}}"#;
    let cached_env: AntigravityEnvelope = serde_json::from_str(cached).unwrap();
    assert!(cached_env.has_valid_usage());
    let cached_usage = cached_env.telemetry().usage.unwrap();
    assert_eq!(cached_usage.input_tokens, 152657 + 1075965);
    assert_eq!(cached_usage.cached_input_tokens, 1075965);
    assert_eq!(cached_usage.output_tokens, 4200);
    for (old, new) in [("616", "800"), ("11072", "1")] {
        let invalid: AntigravityEnvelope = serde_json::from_str(&raw.replace(old, new)).unwrap();
        assert!(!invalid.has_valid_usage());
    }
    let raw = r#"{"status":"ERROR","response":"","error":"Rate limit exceeded"}"#;
    let envelope: AntigravityEnvelope = serde_json::from_str(raw).unwrap();
    assert!(!envelope.is_success());
    assert!(cli_quota_error(AgentCli::Antigravity, raw, ""));
}

#[test]
fn resolves_codex_settings_without_losing_metered_usage() {
    let mut telemetry = codex_cli_telemetry(
        r#"{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}"#,
        "OpenAI Codex v1\n--------\nmodel: gpt-fixture\nreasoning effort: high\n--------",
    );
    let config = codex_config_telemetry(
        r#"model = "gpt-base"
model_reasoning_effort = "medium"
profile = "fixture"
[profiles.fixture]
model = "gpt-profile"
model_reasoning_effort = "low""#,
    );
    assert_eq!(config.model.as_deref(), Some("gpt-profile"));
    assert_eq!(config.effort.as_deref(), Some("low"));
    telemetry.fill_settings(config.model.as_deref(), config.effort.as_deref());
    assert_eq!(telemetry.model.as_deref(), Some("gpt-fixture"));
    assert_eq!(telemetry.effort.as_deref(), Some("high"));
    assert_eq!(telemetry.usage.unwrap().output_tokens, 3);

    let telemetry = codex_cli_telemetry(
        r#"{"type":"response.completed","response":{"model":"gpt-resolved","reasoning":{"effort":"xhigh"}}}"#,
        "",
    );
    assert_eq!(telemetry.model.as_deref(), Some("gpt-resolved"));
    assert_eq!(telemetry.effort.as_deref(), Some("xhigh"));
}

#[test]
fn resolves_claude_envelope_model_and_effort() {
    let telemetry = claude_cli_telemetry(&serde_json::json!({
        "type": "result",
        "model": "",
        "modelUsage": {
            "claude-helper": {"outputTokens": 1},
            "claude-fixture": {"outputTokens": 15}
        },
        "effortLevel": "medium",
        "result": "{\"model\":\"ignored\"}"
    }));
    assert_eq!(telemetry.model.as_deref(), Some("claude-fixture"));
    assert_eq!(telemetry.effort.as_deref(), Some("medium"));
}

#[test]
fn resolves_codex_rollout_and_antigravity_settings_models() {
    let rollout = codex_rollout_telemetry(
        r#"{"type":"session_meta","payload":{"id":"abc"}}
{"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"high"}}"#,
    );
    assert_eq!(rollout.model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(rollout.effort.as_deref(), Some("high"));

    let agy_settings = antigravity_settings_telemetry(&serde_json::json!({
        "userSettings": { "model": "gemini-4-neon", "effort": "medium" }
    }));
    assert_eq!(agy_settings.model.as_deref(), Some("gemini-4-neon"));
    assert_eq!(agy_settings.effort.as_deref(), Some("medium"));
}

//! Structured usage reported by agent CLI processes.
use crate::AgentCli;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Default)]
pub struct CliTelemetry {
    pub model: Option<String>,
    pub usage: Option<CliTokenUsage>,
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
            event["is_error"].as_bool() == Some(true)
                && (error(&event["error"]) || event["result"].as_str().is_some_and(quota_message))
        }),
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

fn model(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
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
    if telemetry.usage.is_none() {
        let legacy = cli_stderr_telemetry(stderr);
        telemetry.model = telemetry.model.or(legacy.model);
        telemetry.usage = legacy.usage;
    }
    if telemetry.model.is_none() {
        telemetry.model = stderr
            .lines()
            .skip_while(|line| !line.starts_with("OpenAI Codex "))
            .skip_while(|line| *line != "--------")
            .skip(1)
            .take_while(|line| *line != "--------")
            .filter_map(|line| line.strip_prefix("model: ").map(str::trim))
            .find(|name| !name.is_empty())
            .map(str::to_owned);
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
            .max_by_key(|(_, usage)| usage["outputTokens"].as_u64().unwrap_or_default())
            .map(|(name, _)| name.clone())
    });
    let usage = tokens(&envelope["usage"]).and_then(|mut usage| {
        usage.add_claude_cache(&envelope["usage"])?;
        usage.total_cost_usd = reported_cost(envelope.get("total_cost_usd"));
        // A malformed reported cost must not look like a valid CLI charge.
        (envelope.get("total_cost_usd").is_none() || usage.total_cost_usd.is_some())
            .then_some(usage)
    });
    CliTelemetry { model, usage }
}

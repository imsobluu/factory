//! Structured usage reported by agent CLI processes.
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Default)]
pub struct CliTelemetry {
    pub model: Option<String>,
    pub usage: Option<CliTokenUsage>,
}

#[derive(Debug, Deserialize)]
pub struct CliTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(skip)]
    pub total_cost_usd: Option<f64>,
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
        usage.total_cost_usd = reported_cost(envelope.get("total_cost_usd"));
        // A malformed reported cost must not look like a valid CLI charge.
        (envelope.get("total_cost_usd").is_none() || usage.total_cost_usd.is_some())
            .then_some(usage)
    });
    CliTelemetry { model, usage }
}

//! Token usage extraction and USD pricing.
use factory_core::{CliTokenUsage, UsageMetrics};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    OpenAi,
    Anthropic,
}

/// One metered upstream call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub provider: Provider,
    pub model: String,
    pub usage: UsageMetrics,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPrice {
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
}

/// Longest-prefix model pricing in USD per million tokens. Unknown models are charged at the most
/// expensive listed rate so budgets fail safe.
#[derive(Debug, Clone, PartialEq)]
pub struct PricingTable {
    entries: Vec<(String, ModelPrice)>,
}

impl Default for PricingTable {
    fn default() -> Self {
        // Anthropic first-party list prices as of 2026-11; OpenAI entries are best-known list
        // prices. Callers can override with `set`.
        let table: &[(&str, f64, f64)] = &[
            ("claude-fable-5-2", 8.0, 40.0),
            ("claude-mythos-5-2", 8.0, 40.0),
            ("claude-fable-5-1", 10.0, 50.0),
            ("claude-mythos-5-1", 10.0, 50.0),
            ("claude-fable-5", 10.0, 50.0),
            ("claude-opus-5-5", 4.0, 20.0),
            ("claude-opus-5", 5.0, 25.0),
            ("claude-opus-4-8", 5.0, 25.0),
            ("claude-opus-4-7", 5.0, 25.0),
            ("claude-opus-4-6", 5.0, 25.0),
            ("claude-opus-4", 15.0, 75.0),
            ("claude-sonnet-5", 2.0, 10.0),
            ("claude-sonnet-4", 3.0, 15.0),
            ("claude-haiku-5-5", 0.10, 0.50),
            ("claude-haiku-4-5", 1.0, 5.0),
            ("gpt-5-mini", 0.25, 2.0),
            ("gpt-5-nano", 0.05, 0.40),
            ("gpt-5", 1.25, 10.0),
            ("gpt-4.1", 2.0, 8.0),
            ("gpt-4o", 2.5, 10.0),
            ("o3", 2.0, 8.0),
            ("o4-mini", 1.1, 4.4),
        ];
        Self {
            entries: table
                .iter()
                .map(|&(m, i, o)| {
                    (
                        m.to_string(),
                        ModelPrice {
                            input_per_mtok: i,
                            output_per_mtok: o,
                        },
                    )
                })
                .collect(),
        }
    }
}

impl PricingTable {
    pub fn set(&mut self, model_prefix: impl Into<String>, price: ModelPrice) {
        let prefix = model_prefix.into();
        self.entries.retain(|(p, _)| *p != prefix);
        self.entries.push((prefix, price));
    }

    pub fn price(&self, model: &str) -> ModelPrice {
        let model = model.rsplit('/').next().unwrap_or(model);
        self.entries
            .iter()
            .filter(|(p, _)| model.starts_with(p.as_str()))
            .max_by_key(|(p, _)| p.len())
            .or_else(|| {
                self.entries
                    .iter()
                    .max_by(|a, b| a.1.output_per_mtok.total_cmp(&b.1.output_per_mtok))
            })
            .map(|(_, price)| *price)
            .unwrap_or(ModelPrice {
                input_per_mtok: 0.0,
                output_per_mtok: 0.0,
            })
    }

    pub fn cost_usd(&self, model: &str, input_tokens: u64, output_tokens: u64) -> f64 {
        let p = self.price(model);
        (input_tokens as f64 * p.input_per_mtok + output_tokens as f64 * p.output_per_mtok) / 1e6
    }

    /// Price CLI usage while preserving total input tokens, including cache hits.
    pub fn cli_usage(&self, model: &str, tokens: &CliTokenUsage) -> UsageMetrics {
        let cost_usd = tokens.total_cost_usd.unwrap_or_else(|| {
            let model_name = model.rsplit('/').next().unwrap_or(model);
            let cached_multiplier = if model_name.starts_with("gpt-5") {
                0.1
            } else if ["gpt-4.1", "o3", "o4-mini"]
                .iter()
                .any(|prefix| model_name.starts_with(prefix))
            {
                0.25
            } else if model_name.starts_with("gpt-4o") {
                0.5
            } else {
                1.0
            };
            let price = self.price(model);
            let cached = tokens.cached_input_tokens.min(tokens.input_tokens);
            let input_usd_per_mtok = (tokens.input_tokens - cached) as f64 * price.input_per_mtok;
            let cached_usd_per_mtok = cached as f64 * price.input_per_mtok * cached_multiplier;
            let output_usd_per_mtok = tokens.output_tokens as f64 * price.output_per_mtok;
            (input_usd_per_mtok + cached_usd_per_mtok + output_usd_per_mtok) / 1e6
        });
        UsageMetrics {
            input_tokens: tokens.input_tokens,
            output_tokens: tokens.output_tokens,
            cost_usd,
        }
    }
}

/// `(input, output)` tokens from an OpenAI (chat/responses) or Anthropic JSON body or SSE event.
// ponytail: Anthropic cache read/write tokens are charged at the full input rate (over-estimates
// cost, never under). Split them out if exact cache pricing matters.
pub fn extract_usage(v: &Value) -> Option<(u64, u64)> {
    let usage = [&v["usage"], &v["response"]["usage"], &v["message"]["usage"]]
        .into_iter()
        .find(|u| u.is_object())?;
    let n = |k: &str| usage[k].as_u64().unwrap_or(0);
    let input = n("input_tokens").max(n("prompt_tokens"))
        + n("cache_creation_input_tokens")
        + n("cache_read_input_tokens");
    let output = n("output_tokens").max(n("completion_tokens"));
    Some((input, output))
}

pub fn extract_model(v: &Value) -> Option<String> {
    [&v["model"], &v["response"]["model"], &v["message"]["model"]]
        .into_iter()
        .find_map(|m| m.as_str())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prices_by_longest_prefix_and_fails_safe() {
        let t = PricingTable::default();
        assert_eq!(t.price("claude-opus-5-5").input_per_mtok, 4.0);
        assert_eq!(t.price("claude-opus-5").input_per_mtok, 5.0);
        assert_eq!(t.price("claude-opus-4-1-20250805").input_per_mtok, 15.0);
        assert_eq!(t.price("gpt-5-mini-2026").input_per_mtok, 0.25);
        assert_eq!(t.price("mystery-model").output_per_mtok, 75.0);
        let cost = t.cost_usd("claude-sonnet-5-5", 1_000_000, 100_000);
        assert!((cost - 3.0).abs() < 1e-9);
    }

    #[test]
    fn prices_codex_cli_cache_and_prefers_turn_totals() {
        let events = r#"
truncated line
{"type":"thread.started","model":"gpt-5-mini-fixture"}
{"type":"item.completed","usage":{"input_tokens":900,"output_tokens":800}}
{"type":"response.completed","response":{"usage":{"input_tokens":50,"output_tokens":10}}}
{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":20}}
"#;
        let telemetry = factory_core::codex_cli_telemetry(events, "");
        let model = telemetry.model.unwrap();
        assert_eq!(model, "gpt-5-mini-fixture");
        let tokens = telemetry.usage.unwrap();
        assert_eq!(tokens.cached_input_tokens, 80);
        let usage = PricingTable::default().cli_usage(&model, &tokens);
        assert_eq!((usage.input_tokens, usage.output_tokens), (100, 20));
        assert!((usage.cost_usd - 0.000047).abs() < 1e-12);
        assert!(factory_core::codex_cli_telemetry(
            r#"{"type":"turn.completed","usage":{"input_tokens":1,"cached_input_tokens":2,"output_tokens":0}}"#, "",
        ).usage.is_none());
    }

    #[test]
    fn extracts_all_usage_shapes() {
        let chat = json!({"usage": {"prompt_tokens": 10, "completion_tokens": 5}});
        let responses = json!({"type": "response.completed", "response": {"usage": {"input_tokens": 7, "output_tokens": 3}}});
        let start = json!({"type": "message_start", "message": {"usage": {"input_tokens": 4, "cache_read_input_tokens": 6, "output_tokens": 1}}});
        assert_eq!(extract_usage(&chat), Some((10, 5)));
        assert_eq!(extract_usage(&responses), Some((7, 3)));
        assert_eq!(extract_usage(&start), Some((10, 1)));
        assert_eq!(extract_usage(&json!({"type": "ping"})), None);
    }
}

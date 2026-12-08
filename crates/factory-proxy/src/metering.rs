//! Token usage extraction and USD pricing.
pub use factory_core::ModelPrice;
use factory_core::{CliTokenUsage, PricingConfig, UsageMetrics};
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

/// Longest-prefix model pricing in USD per million tokens. Unknown models are charged at the most
/// expensive listed rate so budgets fail safe.
#[derive(Debug, Clone, PartialEq)]
pub struct PricingTable {
    entries: Vec<(String, ModelPrice, bool)>,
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
            ("gpt-6.2-astra", 8.0, 40.0),
            ("gpt-6.2-sol", 2.0, 10.0),
            ("gpt-6.1-sol", 2.0, 10.0),
            ("gpt-6.1-terra", 1.0, 5.0),
            ("gpt-6-astra", 10.0, 50.0),
            ("gpt-6-luna", 0.10, 0.50),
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
                    let cache_multiplier = match m {
                        "claude-fable-5-2" | "claude-mythos-5-2" | "claude-fable-5-1"
                        | "claude-mythos-5-1" => 0.025,
                        "claude-opus-5-5" | "claude-sonnet-5-5" | "gpt-6.2-astra"
                        | "gpt-6.2-sol" | "gpt-6.1-sol" | "gpt-6.1-terra" => 0.05,
                        "gpt-4.1" | "o3" | "o4-mini" => 0.25,
                        "gpt-4o" => 0.5,
                        _ => 0.1,
                    };
                    (
                        m.to_string(),
                        ModelPrice {
                            input_per_mtok: i,
                            cached_input_per_mtok: i * cache_multiplier,
                            output_per_mtok: o,
                        },
                        false,
                    )
                })
                .collect(),
        }
    }
}

impl PricingTable {
    pub fn from_config(config: &PricingConfig) -> Self {
        let mut table = Self::default();
        for (model, rate) in &config.models {
            table.set(model, *rate);
        }
        table
    }

    pub fn set(&mut self, model_prefix: impl Into<String>, price: ModelPrice) {
        let prefix = model_prefix.into();
        self.entries.retain(|(p, _, _)| *p != prefix);
        self.entries.push((prefix, price, true));
    }

    fn matching_price(&self, model: &str) -> Option<&(String, ModelPrice, bool)> {
        let leaf = model.rsplit('/').next().unwrap_or(model);
        self.entries
            .iter()
            .filter(|(p, _, _)| model.starts_with(p.as_str()) || leaf.starts_with(p.as_str()))
            .max_by_key(|(p, _, _)| p.len())
    }

    pub fn price(&self, model: &str) -> ModelPrice {
        if let Some((_, price, _)) = self.matching_price(model) {
            return *price;
        }
        let mut fallback = ModelPrice {
            input_per_mtok: 0.0,
            cached_input_per_mtok: 0.0,
            output_per_mtok: 0.0,
        };
        for (_, rate, _) in &self.entries {
            fallback.input_per_mtok = fallback.input_per_mtok.max(rate.input_per_mtok);
            fallback.output_per_mtok = fallback.output_per_mtok.max(rate.output_per_mtok);
        }
        fallback.cached_input_per_mtok = fallback.input_per_mtok;
        fallback
    }

    /// USD saved by serving `cached_input_tokens` at the cached rate instead of uncached input rate.
    pub fn cache_savings_usd(&self, model: &str, cached_input_tokens: u64) -> f64 {
        if cached_input_tokens == 0 {
            return 0.0;
        }
        let price = self.price(model);
        let delta = (price.input_per_mtok - price.cached_input_per_mtok).max(0.0);
        (cached_input_tokens as f64 * delta) / 1e6
    }

    pub fn cost_usd(&self, model: &str, input_tokens: u64, output_tokens: u64) -> f64 {
        self.cli_usage(
            model,
            &CliTokenUsage {
                input_tokens,
                output_tokens,
                ..Default::default()
            },
        )
        .cost_usd
    }

    /// Price CLI usage while preserving total input tokens, including cache hits.
    pub fn cli_usage(&self, model: &str, tokens: &CliTokenUsage) -> UsageMetrics {
        let overridden = self
            .matching_price(model)
            .is_some_and(|(_, _, custom)| *custom);
        let cached = tokens.cached_input_tokens.min(tokens.input_tokens);
        let cost_usd = tokens
            .total_cost_usd
            .filter(|_| !overridden)
            .unwrap_or_else(|| {
                let price = self.price(model);
                let uncached = tokens.input_tokens - cached;
                let writes = tokens.cache_creation_input_tokens.min(uncached);
                let hour = tokens.cache_creation_1h_input_tokens.min(writes);
                let twelve_hours = tokens.cache_creation_12h_input_tokens.min(writes - hour);
                let input_usd_per_mtok = ((uncached - writes) as f64
                    + (writes - hour - twelve_hours) as f64 * 1.25
                    + hour as f64 * 2.0
                    + twelve_hours as f64 * 2.5)
                    * price.input_per_mtok;
                let cached_usd_per_mtok = cached as f64 * price.cached_input_per_mtok;
                let output_usd_per_mtok = tokens.output_tokens as f64 * price.output_per_mtok;
                (input_usd_per_mtok + cached_usd_per_mtok + output_usd_per_mtok) / 1e6
            });
        UsageMetrics {
            input_tokens: tokens.input_tokens,
            cached_input_tokens: cached,
            output_tokens: tokens.output_tokens,
            cost_usd,
        }
    }
}

/// Tokens from an OpenAI (chat/responses) or Anthropic JSON body or SSE event.
pub fn extract_usage(v: &Value) -> Option<CliTokenUsage> {
    let usage = [&v["usage"], &v["response"]["usage"], &v["message"]["usage"]]
        .into_iter()
        .find(|u| u.is_object())?;
    let n = |k: &str| usage[k].as_u64().unwrap_or(0);
    let input_tokens = n("input_tokens").max(n("prompt_tokens"));
    let cached_input_tokens = [
        &usage["input_tokens_details"],
        &usage["prompt_tokens_details"],
    ]
    .into_iter()
    .find_map(|details| details["cached_tokens"].as_u64())
    .unwrap_or(0)
    .min(input_tokens);
    let mut tokens = CliTokenUsage {
        input_tokens,
        cached_input_tokens,
        output_tokens: n("output_tokens").max(n("completion_tokens")),
        ..Default::default()
    };
    tokens.add_claude_cache(usage)?;
    tokens.set_openai_cache_writes(&usage["input_tokens_details"]);
    Some(tokens)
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
        let responses = json!({"type": "response.completed", "response": {"usage": {"input_tokens": 7, "input_tokens_details": {"cached_tokens": 5}, "output_tokens": 3}}});
        let start = json!({"type": "message_start", "message": {"usage": {"input_tokens": 4, "cache_read_input_tokens": 6, "cache_creation_input_tokens": null, "output_tokens": 1}}});
        let counts = |value| {
            let usage = extract_usage(value).unwrap();
            (
                usage.input_tokens,
                usage.cached_input_tokens,
                usage.output_tokens,
            )
        };
        assert_eq!(counts(&chat), (10, 0, 5));
        assert_eq!(counts(&responses), (7, 5, 3));
        assert_eq!(counts(&start), (10, 6, 1));
        assert_eq!(extract_usage(&json!({"type": "ping"})), None);
    }

    #[test]
    fn prices_responses_cache_reads_and_writes_separately() {
        let value = json!({"type": "response.completed", "response": {"model": "gpt-6.2-sol", "usage": {
            "input_tokens": 12_000, "output_tokens": 500, "input_tokens_details": {
                "cached_tokens": 4000, "cache_write_tokens": 7000,
                "cache_write_tokens_details": {"ttl_30m_tokens": 3000, "ttl_12h_tokens": 4000}
            }
        }}});
        let cost =
            PricingTable::default().cli_usage("gpt-6.2-sol", &extract_usage(&value).unwrap());
        assert_eq!(
            (cost.input_tokens, cost.cached_input_tokens),
            (12_000, 4000)
        );
        assert!((cost.cost_usd - 0.0349).abs() < 1e-12);
    }

    #[test]
    fn configured_prices_apply_to_proxy_and_cli_estimates() {
        let base = include_str!("../../../factory.toml");
        let section = "[pricing.models.claude-sonnet-5-fixture]
            input_per_mtok = 4.0
            cached_input_per_mtok = 0.5
            output_per_mtok = 12.0";
        let config = factory_core::FactoryConfig::parse(base, Some(section)).unwrap();
        assert_eq!(
            factory_core::FactoryConfig::parse(base, None)
                .unwrap()
                .pricing
                .models
                .len(),
            0
        );
        for invalid in ["-1.0", "nan", "inf", "4.5"] {
            assert!(
                factory_core::FactoryConfig::parse(
                    base,
                    Some(&section.replace("= 0.5", &format!("= {invalid}")))
                )
                .is_err()
            );
        }
        let pricing = PricingTable::from_config(&config.pricing);
        let value = json!({"usage": {"input_tokens": 20, "cache_read_input_tokens": 70,
            "cache_creation_input_tokens": 10, "output_tokens": 5}, "total_cost_usd": 1.0});
        let model = "anthropic/claude-sonnet-5-fixture-extra";
        let api = pricing.cli_usage(model, &extract_usage(&value).unwrap());
        let cli = pricing.cli_usage(
            model,
            &factory_core::claude_cli_telemetry(&value).usage.unwrap(),
        );
        assert_eq!(api, cli);
        assert_eq!(
            (api.input_tokens, api.cached_input_tokens, api.output_tokens),
            (100, 70, 5)
        );
        assert!((api.cost_usd - 0.000225).abs() < 1e-12);
    }
}

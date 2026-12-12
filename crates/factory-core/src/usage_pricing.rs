//! Historical Usage estimates, following T3 Code's LiteLLM rate and alias rules (MIT).
//! This code is independent of the proxy's conservative execution budget checks.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceOverride {
    #[serde(alias = "inputCostPerMillionTokens")]
    pub input_cost_per_million_tokens: f64,
    #[serde(alias = "outputCostPerMillionTokens")]
    pub output_cost_per_million_tokens: f64,
    #[serde(
        default,
        alias = "cacheReadCostPerMillionTokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_read_cost_per_million_tokens: Option<f64>,
    #[serde(
        default,
        alias = "cacheWriteCostPerMillionTokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_write_cost_per_million_tokens: Option<f64>,
}

impl PriceOverride {
    fn rates(&self) -> TokenRates {
        let input = self.input_cost_per_million_tokens;
        let write = self.cache_write_cost_per_million_tokens.unwrap_or(input) / 1e6;
        TokenRates {
            input: input / 1e6,
            output: self.output_cost_per_million_tokens / 1e6,
            read: self.cache_read_cost_per_million_tokens.unwrap_or(input) / 1e6,
            write,
            write_1h: write,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UsagePricingSettings {
    #[serde(alias = "usagePriceOverrides")]
    pub usage_price_overrides: BTreeMap<String, PriceOverride>,
    #[serde(alias = "usageModelAliases")]
    pub usage_model_aliases: BTreeMap<String, String>,
}

impl UsagePricingSettings {
    pub fn is_valid(&self) -> bool {
        fn name(s: &str) -> bool {
            !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
        }
        self.usage_price_overrides.iter().all(|(model, price)| {
            name(model)
                && [
                    Some(price.input_cost_per_million_tokens),
                    Some(price.output_cost_per_million_tokens),
                    price.cache_read_cost_per_million_tokens,
                    price.cache_write_cost_per_million_tokens,
                ]
                .into_iter()
                .flatten()
                .all(|n| n.is_finite() && n >= 0.0)
        }) && self
            .usage_model_aliases
            .iter()
            .all(|(from, to)| name(from) && name(to))
    }

    /// Aliases are exact and transitive. A cycle leaves the original model unchanged.
    fn resolve<'a>(&'a self, model: &'a str) -> &'a str {
        let mut target = model;
        for _ in 0..=self.usage_model_aliases.len() {
            let Some(next) = self.usage_model_aliases.get(target) else {
                return target;
            };
            target = next;
        }
        model
    }

    fn override_for(&self, model: &str) -> Option<&PriceOverride> {
        let key = model.trim();
        self.usage_price_overrides.get(key).or_else(|| {
            self.usage_price_overrides
                .iter()
                .find(|(k, _)| k.trim() == key)
                .map(|(_, price)| price)
        })
    }

    pub fn refresh_key<'a>(&'a self, event: &'a UsageEvent) -> Option<&'a str> {
        let model = self.resolve(&event.model);
        if self.override_for(model).is_some() {
            return None;
        }
        Some(if model == event.model {
            event.rate_model.as_deref().unwrap_or(model)
        } else {
            model
        })
    }
}

/// One request (or a provider's aggregate over `model_calls` requests). The input
/// categories are disjoint. Reasoning tokens are already included in output.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageEvent {
    pub model: String,
    #[serde(alias = "rateModel", skip_serializing_if = "Option::is_none")]
    pub rate_model: Option<String>,
    pub speed: String,
    #[serde(alias = "uncachedInputTokens")]
    pub uncached_input_tokens: u64,
    #[serde(alias = "cachedInputTokens")]
    pub cached_input_tokens: u64,
    #[serde(alias = "cacheCreationTokens")]
    pub cache_creation_tokens: u64,
    #[serde(alias = "cacheCreation1hTokens")]
    pub cache_creation_1h_tokens: u64,
    #[serde(alias = "outputTokens")]
    pub output_tokens: u64,
    #[serde(alias = "reasoningTokens")]
    pub reasoning_tokens: u64,
    #[serde(alias = "modelCalls")]
    pub model_calls: u64,
    #[serde(alias = "reportedCostUsd", skip_serializing_if = "Option::is_none")]
    pub reported_cost_usd: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PricedUsage {
    pub model: String,
    pub cost_usd: f64,
    pub cache_savings_usd: f64,
    pub input_usd: f64,
    pub cache_read_usd: f64,
    pub cache_write_usd: f64,
    pub output_usd: f64,
    pub speed_premium_usd: f64,
    pub unpriced: bool,
    pub provider_reported: bool,
    pub has_category_cost: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TokenRates {
    input: f64,
    read: f64,
    write: f64,
    write_1h: f64,
    output: f64,
}

impl TokenRates {
    fn read(
        row: &Value,
        suffix: &str,
        parent: Option<Self>,
        default_output: Option<f64>,
    ) -> Option<Self> {
        let number = |name: &str| {
            row.get(format!("{name}{suffix}"))?
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        let input = number("input_cost_per_token")?;
        let output = number("output_cost_per_token").or(default_output)?;
        // LiteLLM sometimes omits cache prices at a context or service tier.
        // Preserve each cache discount relative to that tier's input price.
        let cache = |name: &str, field: fn(Self) -> f64, default| {
            number(name)
                .or_else(|| {
                    let base = parent.filter(|p| p.input > 0.0)?;
                    Some(field(base) / base.input * input)
                })
                .unwrap_or(default)
        };
        let write = cache("cache_creation_input_token_cost", |r| r.write, input);
        Some(Self {
            input,
            output,
            read: cache("cache_read_input_token_cost", |r| r.read, input),
            write,
            write_1h: cache(
                "cache_creation_input_token_cost_above_1hr",
                |r| r.write_1h,
                write,
            ),
        })
    }

    fn scaled(self, by: f64) -> Self {
        Self {
            input: self.input * by,
            read: self.read * by,
            write: self.write * by,
            write_1h: self.write_1h * by,
            output: self.output * by,
        }
    }

    fn costs(self, event: &UsageEvent) -> [f64; 4] {
        let long = event
            .cache_creation_1h_tokens
            .min(event.cache_creation_tokens);
        [
            event.uncached_input_tokens as f64 * self.input,
            event.cached_input_tokens as f64 * self.read,
            (event.cache_creation_tokens - long) as f64 * self.write + long as f64 * self.write_1h,
            event.output_tokens as f64 * self.output,
        ]
    }
}

#[derive(Clone, Copy, Debug)]
struct SpeedRates {
    standard: TokenRates,
    fast: Option<TokenRates>,
    ultrafast: Option<TokenRates>,
}

impl SpeedRates {
    fn read(row: &Value, suffix: &str, standard: TokenRates) -> Self {
        let variant =
            |speed: &str| TokenRates::read(row, &format!("{suffix}_{speed}"), Some(standard), None);
        let fast = row["provider_specific_entry"]["fast"]
            .as_f64()
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|by| standard.scaled(by))
            .or_else(|| variant("priority"));
        Self {
            standard,
            fast,
            ultrafast: variant("ultrafast"),
        }
    }

    fn speed(&self, speed: &str) -> Option<TokenRates> {
        match speed {
            "fast" | "priority" => self.fast,
            "ultrafast" => self.ultrafast,
            _ => None,
        }
    }

    fn merge(&mut self, other: &Self) -> bool {
        if self.standard != other.standard {
            return false;
        }
        for (left, right) in [
            (&mut self.fast, other.fast),
            (&mut self.ultrafast, other.ultrafast),
        ] {
            if left.is_some() && right.is_some() && *left != right {
                return false;
            }
            *left = left.or(right);
        }
        true
    }
}

#[derive(Clone, Debug)]
struct Rate {
    base: SpeedRates,
    tiers: Vec<(u64, SpeedRates)>,
}

fn tier_threshold(key: &str) -> Option<&str> {
    let tail = key.strip_prefix("input_cost_per_token_above_")?;
    let (number, speed) = tail.split_once("k_tokens")?;
    ((1..=7).contains(&number.len())
        && number.bytes().all(|b| b.is_ascii_digit())
        && matches!(speed, "" | "_priority" | "_ultrafast"))
    .then_some(number)
}

impl Rate {
    fn read(row: &Value) -> Option<Self> {
        let base = TokenRates::read(row, "", None, None)?;
        let thresholds: BTreeSet<_> = row
            .as_object()?
            .keys()
            .filter_map(|k| tier_threshold(k))
            .collect();
        let mut tiers = Vec::with_capacity(thresholds.len());
        for threshold in thresholds {
            let suffix = format!("_above_{threshold}k_tokens");
            let prices =
                TokenRates::read(row, &suffix, Some(base), Some(base.output)).unwrap_or(base);
            let tokens = threshold.parse::<u64>().ok()? * 1000;
            tiers.push((tokens, SpeedRates::read(row, &suffix, prices)));
        }
        tiers.sort_by_key(|(tokens, _)| Reverse(*tokens));
        Some(Self {
            base: SpeedRates::read(row, "", base),
            tiers,
        })
    }

    fn rates(&self, event: &UsageEvent) -> (TokenRates, TokenRates) {
        let prompt = (event.uncached_input_tokens as f64
            + event.cached_input_tokens as f64
            + event.cache_creation_tokens as f64)
            / event.model_calls.max(1) as f64;
        let tier = self
            .tiers
            .iter()
            .find(|(threshold, _)| prompt > *threshold as f64)
            .map(|(_, prices)| prices)
            .unwrap_or(&self.base);
        let actual = tier
            .speed(&event.speed)
            .or_else(|| self.base.speed(&event.speed))
            .unwrap_or(tier.standard);
        (actual, tier.standard)
    }

    fn merge(&mut self, other: &Self) -> bool {
        if !self.base.merge(&other.base) {
            return false;
        }
        if self.tiers.is_empty() {
            self.tiers.clone_from(&other.tiers);
            return true;
        }
        other.tiers.is_empty()
            || (self.tiers.len() == other.tiers.len()
                && self
                    .tiers
                    .iter_mut()
                    .zip(&other.tiers)
                    .all(|((a, rate), (b, rhs))| a == b && rate.merge(rhs)))
    }
}

#[derive(Clone, Debug, Default)]
pub struct RateTable(BTreeMap<String, Rate>);

fn lookup_key(model: &str) -> Option<String> {
    let key = model.trim().split('[').next()?.to_lowercase();
    let leaf = key.rsplit('/').next()?;
    if matches!(
        leaf,
        "" | "<synthetic>" | "synthetic" | "opus" | "sonnet" | "haiku" | "fable"
    ) {
        return None;
    }
    Some(key)
}

impl RateTable {
    pub fn from_document(document: &Value) -> Option<Self> {
        let mut rates = BTreeMap::new();
        for (id, row) in document.as_object()? {
            let id = id.trim().to_lowercase();
            if !id.is_empty()
                && let Some(rate) = Rate::read(row)
            {
                rates.insert(id, rate);
            }
        }
        if rates.is_empty() {
            return None;
        }

        // Keep exact keys. Infer an unqualified name only when equally preferred
        // sources agree, even when they provide complementary tier information.
        let mut aliases: BTreeMap<String, (bool, Option<Rate>)> = BTreeMap::new();
        for (key, rate) in &rates {
            let (bare, first_party) = if let Some((_, leaf)) = key.rsplit_once('/') {
                let first = key.split('/').next();
                (
                    leaf,
                    matches!(
                        first,
                        Some(
                            "anthropic"
                                | "deepseek"
                                | "gemini"
                                | "meta"
                                | "mistral"
                                | "openai"
                                | "xai"
                        )
                    ),
                )
            } else if let Some(bare) = key.strip_prefix("anthropic.") {
                (bare, false)
            } else {
                continue;
            };
            if bare.is_empty() || rates.contains_key(bare) {
                continue;
            }
            let Some((first, candidate)) = aliases.get_mut(bare) else {
                aliases.insert(bare.to_owned(), (first_party, Some(rate.clone())));
                continue;
            };
            if !*first && first_party {
                *first = true;
                *candidate = Some(rate.clone());
            } else if *first == first_party
                && let Some(existing) = candidate
                && !existing.merge(rate)
            {
                *candidate = None;
            }
        }
        rates.extend(
            aliases
                .into_iter()
                .filter_map(|(name, (_, rate))| Some((name, rate?))),
        );
        Some(Self(rates))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn is_unlisted_model(&self, model: &str) -> bool {
        lookup_key(model).is_some_and(|key| !self.0.contains_key(&key))
    }

    pub fn is_unlisted(&self, event: &UsageEvent) -> bool {
        self.is_unlisted_model(event.rate_model.as_deref().unwrap_or(&event.model))
    }

    fn lookup(&self, model: &str) -> Option<&Rate> {
        self.0.get(&lookup_key(model)?)
    }

    pub fn price(&self, event: &UsageEvent, settings: &UsagePricingSettings) -> PricedUsage {
        let model = settings.resolve(&event.model);
        let custom = settings.override_for(model);
        let reported = event
            .reported_cost_usd
            .filter(|v| custom.is_none() && v.is_finite() && *v >= 0.0);
        let mut priced = PricedUsage {
            model: model.to_owned(),
            cost_usd: reported.unwrap_or_default(),
            provider_reported: reported.is_some(),
            ..Default::default()
        };
        let (rate, standard) = if let Some(custom) = custom {
            let rate = custom.rates();
            (rate, rate)
        } else {
            let found = if model == event.model {
                event
                    .rate_model
                    .as_deref()
                    .and_then(|key| self.lookup(key))
                    .or_else(|| self.lookup(model))
            } else {
                self.lookup(model).or_else(|| {
                    event
                        .rate_model
                        .as_ref()
                        .and_then(|_| self.lookup(&antigravity_rate_model(model)))
                })
            };
            let Some(rate) = found else {
                priced.unpriced = reported.is_none();
                return priced;
            };
            rate.rates(event)
        };

        let costs = rate.costs(event);
        let total: f64 = costs.iter().sum();
        let savings = event.cached_input_tokens as f64 * (rate.input - rate.read);
        if savings.is_finite() {
            priced.cache_savings_usd = savings;
        }
        if !total.is_finite() || (reported.is_some() && total <= 0.0) {
            priced.unpriced = reported.is_none();
            return priced;
        }
        let scale = reported.map_or(1.0, |value| value / total);
        if !scale.is_finite() {
            return priced;
        }
        priced.cost_usd = reported.unwrap_or(total);
        priced.has_category_cost = true;
        [
            priced.input_usd,
            priced.cache_read_usd,
            priced.cache_write_usd,
            priced.output_usd,
        ] = costs.map(|cost| cost * scale);
        let premium = (total - standard.costs(event).iter().sum::<f64>()) * scale;
        if premium.is_finite() {
            priced.speed_premium_usd = premium;
        }
        priced
    }
}

/// Antigravity sends UI variants and orchestrator identifiers as model names.
pub fn antigravity_rate_model(model: &str) -> String {
    let stripped = match model.rsplit_once('-') {
        Some((prefix, "low")) => prefix.strip_suffix("-extra").unwrap_or(prefix),
        Some((
            prefix,
            "medium" | "high" | "tiered" | "control" | "thinking" | "agent" | "orchestrator"
            | "trial" | "n" | "r",
        )) => prefix,
        _ => model,
    };
    match model {
        "gemini-3-flash-agent"
        | "gemini-3-flash-agent-a"
        | "gemini-3-flash-agent-b"
        | "gemini-3-flash-a"
        | "gemini-3-flash-b" => "gemini-3.5-flash",
        "gemini-3.7-flash-safety-le" => "gemini-3.7-flash",
        "gemini-pro-orchestrator-neon" => "gemini-4-neon",
        "gemini-pro-orchestrator-argon" | "gemini-pro-orchestrator-g1-pro" => "gemini-4-argon",
        "gemini-pro-orchestrator" => "gemini-4-carbon",
        _ if stripped == "gemini-3-flash" => "gemini-3-flash-preview",
        _ => stripped,
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(model: &str) -> UsageEvent {
        UsageEvent {
            model: model.into(),
            uncached_input_tokens: 1,
            ..Default::default()
        }
    }

    #[test]
    fn aliases_are_unambiguous_first_party_and_exact() {
        let a = json!({"input_cost_per_token":2, "output_cost_per_token":3});
        let b = json!({"input_cost_per_token":4, "output_cost_per_token":5});
        let table = RateTable::from_document(&json!({
            "OPENAI/mini":a, "host/mini":b, "one/pro":a, "two/pro":b,
            "one/solo":a, "two/solo":a, "openai/pinned":a, "pinned":b,
            "anthropic.claude-v2":a, "synthetic":a, "invalid": {"input_cost_per_token":1}
        }))
        .unwrap();
        let price = |name| table.price(&event(name), &Default::default());
        assert_eq!(price(" Mini[high] ").cost_usd, 2.0);
        assert_eq!(price("HOST/MINI").cost_usd, 4.0);
        assert_eq!(price("pinned").cost_usd, 4.0);
        assert_eq!(price("solo").cost_usd, 2.0);
        assert_eq!(price("claude-v2").cost_usd, 2.0);
        for name in ["pro", "mini-more", "invalid", "other/pinned"] {
            assert!(price(name).unpriced);
            assert!(table.is_unlisted_model(name));
        }
        assert!(!table.is_unlisted_model("synthetic"));
        assert!(price("synthetic").unpriced);
        assert!(RateTable::from_document(&json!({"bad":[],"blank":null})).is_none());
    }

    #[test]
    fn category_prices_scale_to_reported_cost_except_savings() {
        let table = RateTable::from_document(&json!({"m":{
            "input_cost_per_token":2,"output_cost_per_token":4,
            "cache_read_input_token_cost":0.5,"cache_creation_input_token_cost":3,
            "cache_creation_input_token_cost_above_1hr":4,"provider_specific_entry":{"fast":2}
        }}))
        .unwrap();
        let mut e = UsageEvent {
            cached_input_tokens: 2,
            cache_creation_tokens: 2,
            cache_creation_1h_tokens: 1,
            output_tokens: 1,
            reasoning_tokens: 1,
            speed: "fast".into(),
            ..event("m")
        };
        let raw = table.price(&e, &Default::default());
        assert_eq!(raw.cost_usd, 28.0);
        assert_eq!(raw.speed_premium_usd, 14.0);
        e.reported_cost_usd = Some(7.0);
        let p = table.price(&e, &Default::default());
        assert!(p.provider_reported && p.has_category_cost && !p.unpriced);
        assert_eq!(
            (
                p.input_usd,
                p.cache_read_usd,
                p.cache_write_usd,
                p.output_usd
            ),
            (1.0, 0.5, 3.5, 2.0)
        );
        assert_eq!(p.speed_premium_usd, 3.5);
        assert_eq!(p.cache_savings_usd, 6.0);
        let p = RateTable::default().price(&e, &Default::default());
        assert!(p.provider_reported && !p.has_category_cost && !p.unpriced);
        assert_eq!(p.cost_usd, 7.0);
    }

    #[test]
    fn context_uses_prompt_per_call_and_speed_precedence() {
        let table = RateTable::from_document(&json!({"m":{
            "input_cost_per_token":2,"output_cost_per_token":4,"cache_read_input_token_cost":1,
            "input_cost_per_token_priority":3,"output_cost_per_token_priority":5,
            "input_cost_per_token_above_1k_tokens":6,
            "input_cost_per_token_above_1k_tokens_ultrafast":8,
            "output_cost_per_token_above_1k_tokens_ultrafast":9,
            "input_cost_per_token_above_10k_tokens":12
        }}))
        .unwrap();
        let mut e = UsageEvent {
            uncached_input_tokens: 1000,
            cached_input_tokens: 1000,
            output_tokens: 3,
            model_calls: 2,
            ..event("m")
        };
        let price = |e: &UsageEvent| table.price(e, &Default::default());
        assert_eq!(price(&e).cost_usd, 3012.0);
        e.cache_creation_tokens = 1;
        assert_eq!(price(&e).cost_usd, 9018.0);
        e.speed = "fast".into();
        assert_eq!(price(&e).cost_usd, 4518.0);
        e.speed = "ultrafast".into();
        assert_eq!(price(&e).cost_usd, 12035.0);
        e.model_calls = 1;
        e.uncached_input_tokens = 10000;
        assert_eq!(price(&e).input_usd, 120000.0);
    }

    #[test]
    fn settings_handle_chains_cycles_and_overrides_before_reported_totals() {
        let mut settings:UsagePricingSettings = serde_json::from_value(json!({
            "usageModelAliases":{"a":"b","b":"c","d":"e","e":"d"},
            "usagePriceOverrides":{"c":{"inputCostPerMillionTokens":1.5,"outputCostPerMillionTokens":10}}
        })).unwrap();
        assert!(settings.is_valid());
        let table = RateTable::default();
        let e = UsageEvent {
            uncached_input_tokens: 1_000_000,
            cached_input_tokens: 1_000_000,
            cache_creation_tokens: 1_000_000,
            reported_cost_usd: Some(99.0),
            ..event("a")
        };
        let p = table.price(&e, &settings);
        assert_eq!(p.model, "c");
        assert_eq!(p.cost_usd, 4.5);
        assert!(!p.provider_reported && !p.unpriced);
        assert_eq!(settings.refresh_key(&e), None);
        assert_eq!(settings.refresh_key(&event("d")), Some("d"));
        let roundtrip: UsagePricingSettings =
            serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert_eq!(table.price(&e, &roundtrip).cost_usd, 4.5);
        settings
            .usage_price_overrides
            .get_mut("c")
            .unwrap()
            .cache_read_cost_per_million_tokens = Some(-1.0);
        assert!(!settings.is_valid());
    }

    #[test]
    fn antigravity_routes_rates_without_renaming_usage() {
        assert_eq!(
            antigravity_rate_model("gemini-pro-orchestrator-neon"),
            "gemini-4-neon"
        );
        assert_eq!(
            antigravity_rate_model("gemini-3-flash-agent-a"),
            "gemini-3.5-flash"
        );
        assert_eq!(
            antigravity_rate_model("gemini-3-flash-low"),
            "gemini-3-flash-preview"
        );
        assert_eq!(antigravity_rate_model("gpt-test-extra-low"), "gpt-test");
        let model = "gemini-pro-orchestrator";
        let e = UsageEvent {
            rate_model: Some(antigravity_rate_model(model)),
            ..event(model)
        };
        let table = RateTable::from_document(&json!({
            "gemini-4-carbon":{"input_cost_per_token":2,"output_cost_per_token":4}
        }))
        .unwrap();
        let p = table.price(&e, &Default::default());
        assert!(!table.is_unlisted(&e));
        assert_eq!(p.model, model);
        assert_eq!(p.cost_usd, 2.0);
    }
}

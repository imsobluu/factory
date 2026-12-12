//! Quota snapshots and model catalogs observed in managed provider sessions.
use factory_core::{AgentCli, ProviderModelCatalog, ProviderModelInfo};
pub(crate) use factory_core::{codex_rollout_limits, parse_claude_usage, parse_codex_rate_limits};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
};

static MODEL_CATALOGS: OnceLock<Mutex<BTreeMap<AgentCli, ProviderModelCatalog>>> = OnceLock::new();

pub(crate) fn record_model_catalog(catalog: ProviderModelCatalog) {
    if catalog.models.is_empty() || !catalog.is_valid() {
        return;
    }
    if let Ok(mut map) = MODEL_CATALOGS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
    {
        map.insert(catalog.provider, catalog);
    }
}

/// Returns all live provider model catalogs observed during managed sessions, sorted by provider.
pub(crate) fn cached_model_catalogs() -> Vec<ProviderModelCatalog> {
    MODEL_CATALOGS
        .get()
        .and_then(|lock| lock.lock().ok())
        .map(|map| map.values().cloned().collect())
        .unwrap_or_default()
}

const MAX_CATALOG_MODELS: usize = 128;
const MAX_MODEL_EFFORTS: usize = 16;

fn clean_catalog_text(raw: &str, max_len: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn extract_efforts_from_array(items: &[Value]) -> Vec<String> {
    let mut efforts = Vec::new();
    for item in items {
        let candidate = item.as_str().or_else(|| {
            item.get("reasoningEffort")
                .or_else(|| item.get("reasoning_effort"))
                .or_else(|| item.get("effort"))
                .or_else(|| item.get("value"))
                .or_else(|| item.get("level"))
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
        });
        if let Some(raw) = candidate
            && let Some(clean) = clean_catalog_text(raw, 32)
            && !efforts.contains(&clean)
        {
            efforts.push(clean);
            if efforts.len() >= MAX_MODEL_EFFORTS {
                break;
            }
        }
    }
    efforts
}

fn push_or_merge_model(models: &mut Vec<ProviderModelInfo>, info: ProviderModelInfo) {
    if !info.is_valid() {
        return;
    }
    if let Some(existing) = models.iter_mut().find(|m| m.id == info.id) {
        existing.is_default |= info.is_default;
        if existing.display_name.is_none() {
            existing.display_name = info.display_name;
        }
        for effort in info.supported_efforts {
            if existing.supported_efforts.len() >= MAX_MODEL_EFFORTS {
                break;
            }
            if !existing.supported_efforts.contains(&effort) {
                existing.supported_efforts.push(effort);
            }
        }
        if existing.default_effort.is_none() {
            existing.default_effort = info.default_effort;
        }
    } else if models.len() < MAX_CATALOG_MODELS {
        models.push(info);
    }
}

pub(crate) fn parse_antigravity_model_catalog(
    session: &Value,
    updated_at: i64,
) -> Option<ProviderModelCatalog> {
    let list = session.get("models")?;
    let mut models = Vec::new();
    for item in list.get("availableModels")?.as_array()? {
        let Some(id) = item["modelId"]
            .as_str()
            .and_then(|s| clean_catalog_text(s, 128))
        else {
            continue;
        };
        push_or_merge_model(
            &mut models,
            ProviderModelInfo {
                is_default: list["currentModelId"].as_str() == Some(id.as_str()),
                id,
                display_name: item["name"]
                    .as_str()
                    .and_then(|s| clean_catalog_text(s, 128)),
                supported_efforts: vec![],
                default_effort: None,
            },
        );
    }
    if models.is_empty() {
        return None;
    }
    let catalog = ProviderModelCatalog {
        provider: AgentCli::Antigravity,
        models,
        updated_at,
    };
    catalog.is_valid().then_some(catalog)
}

pub(crate) fn parse_codex_model_catalog(
    rpc_response: &Value,
    updated_at: i64,
) -> Option<ProviderModelCatalog> {
    let list = rpc_response
        .get("result")
        .and_then(|r| r.get("data").or_else(|| r.get("models")))
        .and_then(Value::as_array)?;
    let mut models = Vec::new();
    for item in list {
        let Some(id) = item
            .get("model")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 128))
        else {
            continue;
        };
        let display_name = item
            .get("displayName")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 128));
        let is_default = item
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let supported_efforts = item
            .get("supportedReasoningEfforts")
            .or_else(|| item.get("supportedEfforts"))
            .and_then(Value::as_array)
            .map(|arr| extract_efforts_from_array(arr))
            .unwrap_or_default();
        let default_effort = item
            .get("defaultReasoningEffort")
            .or_else(|| item.get("defaultEffort"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 32));
        push_or_merge_model(
            &mut models,
            ProviderModelInfo {
                id,
                display_name,
                is_default,
                supported_efforts,
                default_effort,
            },
        );
    }
    if models.is_empty() {
        return None;
    }
    let catalog = ProviderModelCatalog {
        provider: AgentCli::Codex,
        models,
        updated_at: updated_at.max(0),
    };
    catalog.is_valid().then_some(catalog)
}

pub(crate) fn parse_claude_model_catalog(
    control_response: &Value,
    updated_at: i64,
) -> Option<ProviderModelCatalog> {
    let list = control_response
        .get("response")
        .and_then(|r| {
            r.get("response")
                .and_then(|inner| inner.get("models"))
                .or_else(|| r.get("models"))
        })
        .and_then(Value::as_array)?;
    let mut models = Vec::new();
    for item in list {
        let value_str = item.get("value").and_then(Value::as_str).map(str::trim);
        let is_default = item
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || value_str == Some("default");
        let raw_id = item
            .get("resolvedModel")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
            .or_else(|| value_str.filter(|v| !v.eq_ignore_ascii_case("default")));
        let Some(id) = raw_id.and_then(|s| clean_catalog_text(s, 128)) else {
            continue;
        };
        let display_name = item
            .get("displayName")
            .or_else(|| item.get("label"))
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 128));
        let default_effort = item
            .get("defaultEffort")
            .or_else(|| item.get("defaultReasoningEffort"))
            .or_else(|| item.get("defaultEffortLevel"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 32));
        let mut supported_efforts = item
            .get("supportedEfforts")
            .or_else(|| item.get("efforts"))
            .or_else(|| item.get("supportedEffortLevels"))
            .or_else(|| item.get("supportedReasoningEfforts"))
            .and_then(Value::as_array)
            .map(|arr| extract_efforts_from_array(arr))
            .unwrap_or_default();
        if supported_efforts.is_empty() {
            let advertises_effort = [
                "supportsEffort",
                "supportsThinking",
                "supportsAdaptiveThinking",
                "thinking",
            ]
            .iter()
            .any(|k| item.get(*k).and_then(Value::as_bool) == Some(true))
                || default_effort.is_some();
            if advertises_effort {
                supported_efforts = ["low", "medium", "high", "xhigh"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
            }
        }
        push_or_merge_model(
            &mut models,
            ProviderModelInfo {
                id,
                display_name,
                is_default,
                supported_efforts,
                default_effort,
            },
        );
    }
    if models.is_empty() {
        return None;
    }
    let catalog = ProviderModelCatalog {
        provider: AgentCli::Claude,
        models,
        updated_at: updated_at.max(0),
    };
    catalog.is_valid().then_some(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn antigravity_catalog_uses_the_managed_acp_session() {
        let response = json!({"models": {
            "currentModelId": "gemini-pro",
            "availableModels": [
                {"modelId":"gemini-pro", "name":"Gemini Pro"},
                {"modelId":"gemini-pro"}, {"modelId":" "}
            ]
        }});
        let catalog = parse_antigravity_model_catalog(&response, 100).unwrap();
        assert_eq!(catalog.provider, AgentCli::Antigravity);
        assert_eq!(catalog.models.len(), 1);
        assert!(catalog.models[0].is_default);
        assert_eq!(catalog.models[0].id, "gemini-pro");
    }

    #[test]
    fn parses_codex_model_catalog_with_string_and_object_efforts() {
        let rpc = json!({
            "id": 3,
            "result": {
                "data": [
                    {
                        "id": "gpt-5.4",
                        "model": "gpt-5.4",
                        "displayName": "GPT-5.4",
                        "isDefault": true,
                        "supportedReasoningEfforts": [
                            { "reasoningEffort": "low", "description": "Fast" },
                            { "reasoningEffort": "medium", "description": "Balanced" },
                            { "reasoningEffort": "high", "description": "Deep" },
                            { "reasoningEffort": "xhigh", "description": "Max" }
                        ],
                        "defaultReasoningEffort": "medium"
                    },
                    {
                        "id": "gpt-5.3-codex",
                        "name": "GPT-5.3 Codex",
                        "isDefault": false,
                        "supportedReasoningEfforts": ["low", "medium", "high"],
                        "defaultReasoningEffort": "high"
                    },
                    {
                        "id": "bad\ncontrol",
                        "displayName": "Invalid"
                    }
                ]
            }
        });
        let catalog = parse_codex_model_catalog(&rpc, 1_796_700_000).expect("codex catalog");
        assert!(catalog.is_valid());
        assert_eq!(catalog.provider, AgentCli::Codex);
        assert_eq!(catalog.updated_at, 1_796_700_000);
        assert_eq!(catalog.models.len(), 2);

        assert_eq!(catalog.models[0].id, "gpt-5.4");
        assert_eq!(catalog.models[0].display_name.as_deref(), Some("GPT-5.4"));
        assert!(catalog.models[0].is_default);
        assert_eq!(
            catalog.models[0].supported_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(catalog.models[0].default_effort.as_deref(), Some("medium"));

        assert_eq!(catalog.models[1].id, "gpt-5.3-codex");
        assert_eq!(
            catalog.models[1].display_name.as_deref(),
            Some("GPT-5.3 Codex")
        );
        assert!(!catalog.models[1].is_default);
        assert_eq!(
            catalog.models[1].supported_efforts,
            vec!["low", "medium", "high"]
        );
        assert_eq!(catalog.models[1].default_effort.as_deref(), Some("high"));
    }

    #[test]
    fn parses_claude_model_catalog_with_explicit_and_default_efforts() {
        let resp = json!({
            "type": "control_response",
            "response": {
                "request_id": "1",
                "response": {
                    "models": [
                        {
                            "value": "default",
                            "resolvedModel": "claude-sonnet-4-6",
                            "displayName": "Sonnet 4.6",
                            "supportsThinking": true
                        },
                        {
                            "value": "opus",
                            "resolvedModel": "claude-opus-4-6",
                            "label": "Opus 4.6",
                            "supportedEfforts": ["low", "medium", "high"],
                            "defaultEffort": "high"
                        },
                        {
                            "id": "claude-haiku-4-5",
                            "displayName": "Haiku 4.5"
                        }
                    ]
                }
            }
        });
        let catalog = parse_claude_model_catalog(&resp, 1_796_700_123).expect("claude catalog");
        assert!(catalog.is_valid());
        assert_eq!(catalog.provider, AgentCli::Claude);
        assert_eq!(catalog.models.len(), 3);

        assert_eq!(catalog.models[0].id, "claude-sonnet-4-6");
        assert_eq!(
            catalog.models[0].display_name.as_deref(),
            Some("Sonnet 4.6")
        );
        assert!(catalog.models[0].is_default);
        assert_eq!(
            catalog.models[0].supported_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );

        assert_eq!(catalog.models[1].id, "claude-opus-4-6");
        assert_eq!(catalog.models[1].display_name.as_deref(), Some("Opus 4.6"));
        assert!(!catalog.models[1].is_default);
        assert_eq!(
            catalog.models[1].supported_efforts,
            vec!["low", "medium", "high"]
        );
        assert_eq!(catalog.models[1].default_effort.as_deref(), Some("high"));

        assert_eq!(catalog.models[2].id, "claude-haiku-4-5");
        assert!(catalog.models[2].supported_efforts.is_empty());

        // Also supports `response.models` shape directly.
        let flat = json!({
            "type": "control_response",
            "response": {
                "models": [
                    { "value": "claude-opus-4-6", "isDefault": true, "efforts": ["medium", "high"] }
                ]
            }
        });
        let flat_catalog = parse_claude_model_catalog(&flat, 1_796_700_200).expect("flat catalog");
        assert_eq!(flat_catalog.models.len(), 1);
        assert_eq!(flat_catalog.models[0].id, "claude-opus-4-6");
        assert!(flat_catalog.models[0].is_default);
        assert_eq!(
            flat_catalog.models[0].supported_efforts,
            vec!["medium", "high"]
        );
    }
}

//! Scoped, read-only MCP toolshed (JSON-RPC 2.0 over HTTP POST).
use factory_core::{BlueprintKind, FeatureMap, ProxyConfig, RepoConfig};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

pub const DEFAULT_MAX_MCP_TOOLS: usize = 15;
pub const REPO_INFO_TOOL: &str = "factory_repo_info";
pub const FEATURE_MAP_TOOL: &str = "factory_feature_map";
pub const ERR_TOOL_NOT_ALLOWED: i64 = -32003;

/// A read-only tool exposed to sandboxed agents.
pub trait McpToolHandler: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    /// Runs on a blocking thread. Must not mutate anything.
    fn call(&self, arguments: &Value) -> Result<Value, String>;
}

/// Tools the active Blueprint may see and call, capped at `max_tools`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolScope {
    allowed: BTreeSet<String>,
    max_tools: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid MCP tool scope: max_tools {max_tools} must be within 1..={cap}")]
pub struct ScopeError {
    pub max_tools: usize,
    pub cap: usize,
}

impl ToolScope {
    pub fn new(
        allowed: impl IntoIterator<Item = impl Into<String>>,
        max_tools: usize,
        config: &ProxyConfig,
    ) -> Result<Self, ScopeError> {
        let cap = config.max_mcp_tools;
        if max_tools == 0 || max_tools > cap {
            return Err(ScopeError { max_tools, cap });
        }
        Ok(Self {
            allowed: allowed.into_iter().map(Into::into).collect(),
            max_tools,
        })
    }

    /// Exposes nothing. The default until a Blueprint scope is set.
    pub fn deny_all() -> Self {
        Self {
            allowed: BTreeSet::new(),
            max_tools: DEFAULT_MAX_MCP_TOOLS,
        }
    }

    pub fn for_blueprint(kind: BlueprintKind, config: &ProxyConfig) -> Result<Self, ScopeError> {
        let tools: &[&str] = match kind {
            BlueprintKind::Bugfix
            | BlueprintKind::Feature
            | BlueprintKind::Security
            | BlueprintKind::Gc => &[REPO_INFO_TOOL, FEATURE_MAP_TOOL],
            BlueprintKind::Compact => &[REPO_INFO_TOOL],
        };
        Self::new(tools.iter().copied(), config.max_mcp_tools, config)
    }

    /// Registered tools permitted by this scope, sorted by name and capped.
    pub fn effective<'a>(
        &self,
        registry: &'a [Arc<dyn McpToolHandler>],
    ) -> Vec<&'a Arc<dyn McpToolHandler>> {
        let mut tools: Vec<_> = registry
            .iter()
            .filter(|t| self.allowed.contains(t.name()))
            .collect();
        tools.sort_by(|a, b| a.name().cmp(b.name()));
        tools.dedup_by(|a, b| a.name() == b.name());
        tools.truncate(self.max_tools);
        tools
    }
}

/// Non-secret facts about the target repository.
pub struct RepoInfoTool {
    info: Value,
}

impl RepoInfoTool {
    pub fn new(repo: &str, config: &RepoConfig) -> Self {
        Self {
            info: json!({
                "repo": repo,
                "host": config.host,
                "default_branch": config.default_branch,
                "build_class": config.build_class,
                "risk_tier": config.risk_tier,
                "public": config.public,
                "ui_globs": config.ui_globs,
                "security_globs": config.security_globs,
                "notes": config.notes,
            }),
        }
    }
}

impl McpToolHandler for RepoInfoTool {
    fn name(&self) -> &str {
        REPO_INFO_TOOL
    }
    fn description(&self) -> &str {
        "Repository metadata: host, default branch, build class, risk tier, UI/security globs."
    }
    fn call(&self, _arguments: &Value) -> Result<Value, String> {
        Ok(self.info.clone())
    }
}

/// The repository Feature Map (`.json` / `.toml`), optionally filtered to one flow.
pub struct FeatureMapTool {
    path: PathBuf,
}

impl FeatureMapTool {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl McpToolHandler for FeatureMapTool {
    fn name(&self) -> &str {
        FEATURE_MAP_TOOL
    }
    fn description(&self) -> &str {
        "Feature Map flows with their path globs and checks. Optional `flow` filters by name."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"flow": {"type": "string"}},
            "additionalProperties": false
        })
    }
    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let mut map = FeatureMap::load(&self.path).map_err(|e| e.to_string())?;
        if let Some(flow) = arguments["flow"].as_str() {
            map.flows.retain(|f| f.name == flow);
        }
        serde_json::to_value(map).map_err(|e| e.to_string())
    }
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// Handle one JSON-RPC message. `None` means it was a notification (no response body).
pub(crate) async fn handle_rpc(
    scope: &ToolScope,
    registry: &[Arc<dyn McpToolHandler>],
    body: &[u8],
) -> Option<Value> {
    let Ok(req) = serde_json::from_slice::<Value>(body) else {
        return Some(rpc_error(Value::Null, -32700, "parse error"));
    };
    let id = req.get("id").cloned();
    let method = req["method"].as_str();
    if req["jsonrpc"] != "2.0" || method.is_none() {
        return Some(rpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "invalid request",
        ));
    }
    let id = id?; // notifications (e.g. notifications/initialized) get no response
    let params = &req["params"];
    Some(match method.unwrap_or_default() {
        "initialize" => rpc_result(
            id,
            json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "factory-proxy", "version": env!("CARGO_PKG_VERSION")},
            }),
        ),
        "ping" => rpc_result(id, json!({})),
        "tools/list" => {
            let tools: Vec<Value> = scope
                .effective(registry)
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name(),
                        "description": t.description(),
                        "inputSchema": t.input_schema(),
                    })
                })
                .collect();
            rpc_result(id, json!({"tools": tools}))
        }
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let Some(tool) = scope
                .effective(registry)
                .into_iter()
                .find(|t| t.name() == name)
                .cloned()
            else {
                return Some(rpc_error(
                    id,
                    ERR_TOOL_NOT_ALLOWED,
                    "tool not allowed in active blueprint scope",
                ));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let outcome = tokio::task::spawn_blocking(move || tool.call(&args))
                .await
                .unwrap_or_else(|e| Err(format!("tool panicked: {e}")));
            let (text, is_error) = match outcome {
                Ok(v) => (v.to_string(), false),
                Err(e) => (e, true),
            };
            rpc_result(
                id,
                json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
            )
        }
        _ => rpc_error(id, -32601, "method not found"),
    })
}

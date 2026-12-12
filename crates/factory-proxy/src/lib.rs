//! Host/coordinator zero-secret LLM proxy and scoped MCP gateway.
mod mcp;
mod metering;
mod rate_limits;
mod relay;
mod server;
#[cfg(test)]
mod tests;

pub use mcp::{
    DEFAULT_MAX_MCP_TOOLS, ERR_TOOL_NOT_ALLOWED, FEATURE_MAP_TOOL, FeatureMapTool, McpToolHandler,
    REPO_INFO_TOOL, RepoInfoTool, ScopeError, ToolScope,
};
pub use metering::{ModelPrice, PricingTable, Provider, TurnUsage, extract_model, extract_usage};
pub use rate_limits::snapshot as rate_limit_snapshot;
pub use relay::{
    DEFAULT_ANTHROPIC_VERSION, DEFAULT_GEMINI_UPSTREAM, RelayTarget, allowed_agent_endpoint,
    build_relay_client, relay_provider_request, validate_provider_api_key, validate_upstream_url,
};
pub use server::{
    DEFAULT_ANTHROPIC_UPSTREAM, DEFAULT_MIN_REQUEST_RESERVE_USD, DEFAULT_OPENAI_UPSTREAM,
    ProxyConfigRuntime, ProxyError, ProxyServer, ProxySession, RateLimitHook, UsageHook,
    constant_time_eq,
};

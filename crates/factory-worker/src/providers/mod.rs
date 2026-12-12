//! Native Rust structured RPC drivers (`codex app-server`, `claude stream-json`, `agy acp`)
//! executing inside Factory's fail-closed OS sandbox (`factory-sandbox`).
//!
//! Adapted from T3 Code Nightly Release (`v0.1.16-nightly.20261211.6068`) wire protocols
//! while preserving Factory's strict OS isolation, process-group reaping, and secret redaction.

pub mod antigravity_rpc;
pub mod claude_rpc;
pub mod codex_rpc;

use factory_core::{
    AgentCli, ProviderTransportMode, RunStatus, SandboxError, SandboxSpec, SandboxedCommand,
    UsageMetrics,
};
use factory_sandbox::{SandboxedChild, spawn_sandboxed_process};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};
use thiserror::Error;

/// Live structured progress events emitted by an RPC driver during an active turn.
#[derive(Debug, Clone, PartialEq)]
pub enum RpcTurnEvent {
    Status(String),
    AssistantDelta(String),
    ToolActivity {
        tool: String,
        detail: Option<String>,
    },
    Usage(UsageMetrics),
    /// Numeric quota observations from the current managed CLI session.
    PlanLimits(factory_core::ProviderPlanLimits),
    ModelCatalog(factory_core::ProviderModelCatalog),
    RateLimit {
        summary: String,
        resets_at: Option<i64>,
    },
}

impl RpcTurnEvent {
    /// Format a compact, single-line operator status event suitable for `Task::event` / SSE.
    pub fn format_log_line(&self) -> Option<String> {
        match self {
            Self::Status(msg) => {
                let clean = sanitize_event_text(msg, 160);
                (!clean.is_empty()).then(|| format!("[rpc] {clean}"))
            }
            Self::ToolActivity { tool, detail } => {
                let tool_clean = sanitize_event_text(tool, 48);
                if tool_clean.is_empty() {
                    return None;
                }
                match detail.as_deref().map(|d| sanitize_event_text(d, 120)) {
                    Some(d) if !d.is_empty() => Some(format!("[rpc] tool {tool_clean}: {d}")),
                    _ => Some(format!("[rpc] tool {tool_clean}")),
                }
            }
            Self::RateLimit { summary, resets_at } => {
                let clean = sanitize_event_text(summary, 140);
                if clean.is_empty() {
                    return None;
                }
                match resets_at {
                    Some(ts) => Some(format!("[rpc] rate limit: {clean} (resets_at={ts})")),
                    None => Some(format!("[rpc] rate limit: {clean}")),
                }
            }
            Self::AssistantDelta(_)
            | Self::Usage(_)
            | Self::PlanLimits(_)
            | Self::ModelCatalog(_) => None,
        }
    }
}

/// Optional callback invoked synchronously as RPC progress events arrive.
pub type RpcEventSink = Arc<dyn Fn(RpcTurnEvent) + Send + Sync>;

/// Input parameters for a single RPC-driven builder turn.
pub struct RpcTurnRequest<'a> {
    pub cli: AgentCli,
    pub prompt: &'a str,
    pub worktree: &'a Path,
    pub spec: &'a SandboxSpec,
    pub env: &'a BTreeMap<String, String>,
    pub extra_cli_args: &'a [String],
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub managed_oauth: bool,
    pub pooled_file_auth: bool,
    pub timeout: Duration,
    pub max_budget_usd: Option<f64>,
    pub mcp_url: Option<&'a str>,
    pub mcp_nonce: Option<&'a str>,
    pub event_sink: Option<RpcEventSink>,
}

/// Completed output of an RPC-driven turn.
#[derive(Debug, Clone)]
pub struct RpcTurnOutcome {
    pub status: RunStatus,
    pub last_message: String,
    pub usage: Option<UsageMetrics>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub quota_limited: bool,
    pub quota_reset_at: Option<i64>,
    pub transcript: Option<String>,
    pub raw_log: String,
}

/// Typed RPC driver errors separating pre-turn startup failures (safe for `RpcWithFallback`)
/// from mid-turn failures (never silently retried on a potentially mutated worktree).
#[derive(Debug, Error)]
pub enum RpcDriverError {
    #[error("RPC driver startup unavailable: {0}")]
    StartupUnavailable(String),
    #[error("RPC turn failed: {0}")]
    TurnFailed(String),
    #[error("RPC turn timed out")]
    TimedOut,
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error("RPC I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl RpcDriverError {
    /// True ONLY when failure happened before the agent could start executing worktree edits,
    /// making fallback to the one-shot headless CLI safe.
    pub fn is_fallback_eligible(&self) -> bool {
        matches!(self, Self::StartupUnavailable(_))
    }
}

/// Abstraction for spawning streaming sandboxed child processes so production always uses
/// `factory_sandbox::spawn_sandboxed_process` while unit tests can inject mock RPC fixtures.
pub trait RpcProcessLauncher: Send + Sync {
    fn spawn(
        &self,
        spec: &SandboxSpec,
        command: &SandboxedCommand,
    ) -> Result<SandboxedChild, SandboxError>;
}

/// Production process launcher enforcing `factory_sandbox::spawn_sandboxed_process`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SandboxProcessLauncher;

impl RpcProcessLauncher for SandboxProcessLauncher {
    fn spawn(
        &self,
        spec: &SandboxSpec,
        command: &SandboxedCommand,
    ) -> Result<SandboxedChild, SandboxError> {
        spawn_sandboxed_process(spec, command)
    }
}

/// Resolve the active builder transport mode, honoring an explicit `FACTORY_PROVIDER_TRANSPORT`
/// environment override (`cli`, `rpc_with_fallback`, `rpc-with-fallback`, `auto`, `rpc`) when set.
pub fn resolve_transport_mode(configured: ProviderTransportMode) -> ProviderTransportMode {
    resolve_transport_mode_with(
        configured,
        std::env::var("FACTORY_PROVIDER_TRANSPORT").ok().as_deref(),
    )
}

pub(crate) fn resolve_transport_mode_with(
    configured: ProviderTransportMode,
    env_override: Option<&str>,
) -> ProviderTransportMode {
    env_override
        .and_then(ProviderTransportMode::parse_override)
        .unwrap_or(configured)
}

/// Dispatch an RPC builder turn to the appropriate native Rust driver.
pub async fn run_rpc_turn(
    req: &RpcTurnRequest<'_>,
    launcher: &dyn RpcProcessLauncher,
) -> Result<RpcTurnOutcome, RpcDriverError> {
    match req.cli {
        AgentCli::Codex => codex_rpc::run_turn(req, launcher).await,
        AgentCli::Claude => claude_rpc::run_turn(req, launcher).await,
        AgentCli::Antigravity => antigravity_rpc::run_turn(req, launcher).await,
    }
}

/// Emit an event if an `RpcEventSink` is attached.
pub(crate) fn emit_event(req: &RpcTurnRequest<'_>, event: RpcTurnEvent) {
    if let Some(sink) = &req.event_sink {
        sink(event);
    }
}

/// Sanitize control characters and bound single-line event text.
pub(crate) fn sanitize_event_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for ch in raw.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(mapped);
            last_space = false;
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.trim().to_owned()
}
